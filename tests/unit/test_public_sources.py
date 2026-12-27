"""The public source registry: shape, politeness, the user's registry file, connect-by-name
(no network), against the daemon binary."""

import subprocess
import threading
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import orjson

import pytest
from mcp import Client
from mcp.types import TextContent

from tests.blackbox import harness
from tests.unit.conftest import shared_fixture_source

pytestmark = pytest.mark.blackbox

EXPECTED = {
    "grafana-play",
    "wikimedia-thanos",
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
        return orjson.loads(text(await client.call_tool("public_sources", {})))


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
        listed = orjson.loads(text(await client.call_tool("source_list", {})))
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


@contextmanager
def _fake_prometheus():
    """A local server answering every request as a Prometheus API success; records the paths."""
    seen: list[str] = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):  # noqa: N802
            seen.append(self.path)
            body = orjson.dumps(
                {"status": "success", "data": {"version": "0.0-test", "resultType": "vector",
                                               "result": []}}
            )  # fmt: skip
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        do_POST = do_GET  # noqa: N815

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_address[1]}", seen
    finally:
        server.shutdown()
        server.server_close()


def _local_sources(url: str) -> str:
    """Registry entries at the fake server: one plain, one behind a Grafana datasource proxy."""
    return f"""
[[source]]
name = "lab-direct"
url = "{url}/prom"
backend = "prometheus"
max_range = "1d"
suggested_use = "A local Prometheus"
politeness = {{ max_concurrency = 1, min_interval_ms = 500, timeout_s = 30 }}

[[source]]
name = "lab-vm"
url = "https://lab.example/grafana/api/datasources/proxy/uid/lab-vm"
backend = "victoriametrics"
flavor = "victoriametrics"
max_range = "15d"
suggested_use = "A lab's metrics behind its Grafana"
politeness = {{ max_concurrency = 2, min_interval_ms = 700, timeout_s = 45 }}
"""


async def test_source_connect_by_name_carries_the_registry_entry_and_its_politeness(tmp_path):
    with _fake_prometheus() as (url, seen):
        path = tmp_path / "sources.toml"
        path.write_text(_local_sources(url))
        with _daemon(tmp_path, {"TN_SOURCES_FILE": str(path)}) as d:
            async with Client(f"{d.url}/mcp") as client:
                r = await client.call_tool("source_connect", {"name": "lab-direct"})
                assert not r.is_error, text(r)
                listed = orjson.loads(text(await client.call_tool("source_list", {})))
    out = orjson.loads(text(r))
    assert out["source"]["url"] == f"{url}/prom"
    assert out["source"]["flavor"] == "prometheus"
    pol = out["source"]["politeness"]
    assert (pol["max_concurrency"], pol["min_interval_ms"]) == (1, 500)
    assert pol["max_range_s"] == 86_400
    assert out["status"]["reachable"] is True, out
    assert "lab-direct" in {s["name"] for s in listed["sources"]}
    assert seen and all(p.startswith("/prom/") for p in seen), seen


async def test_source_connect_a_registry_source_at_another_grafana(tmp_path):
    """`grafana` swaps the entry's Grafana base and keeps its datasource path (a local copy of
    the same Grafana); the entry's flavor and politeness come along."""
    with _fake_prometheus() as (url, seen):
        path = tmp_path / "sources.toml"
        path.write_text(_local_sources(url))
        with _daemon(tmp_path, {"TN_SOURCES_FILE": str(path)}) as d:
            async with Client(f"{d.url}/mcp") as client:
                r = await client.call_tool(
                    "source_connect", {"name": "lab-vm", "grafana": f"{url}/grafana/"}
                )
                plain = await client.call_tool(
                    "source_connect", {"name": "lab-direct", "grafana": f"{url}/grafana"}
                )
    assert not r.is_error, text(r)
    out = orjson.loads(text(r))
    assert out["source"]["url"] == f"{url}/grafana/api/datasources/proxy/uid/lab-vm"
    assert out["source"]["flavor"] == "victoriametrics"
    assert out["source"]["politeness"]["max_concurrency"] == 2
    assert any(p.startswith("/grafana/api/datasources/proxy/uid/lab-vm/") for p in seen), seen
    # an entry not behind a Grafana proxy is not a registry connect: grafana then needs a uid
    assert plain.is_error and "uid" in text(plain)


@pytest.mark.parametrize(
    "bad",
    [
        '[[source]]\nname = "x"\n',  # required fields missing
        "[[source]\nname = ",  # not TOML
        USER_SOURCES.replace('backend = "prometheus"', 'backend = "influx"'),
        USER_SOURCES.replace('name = "lab"', 'name = "Lab Metrics"'),
    ],
    ids=["missing-fields", "not-toml", "bad-backend", "bad-name"],
)
def test_a_bad_user_registry_file_refuses_to_start_naming_it(tmp_path, bad):
    """A user file that does not parse or validate is never skipped: the daemon refuses to
    start with a message naming it (not a panic, not a daemon without the user's entries)."""
    spec = harness.daemon_spec()
    if harness.is_attached():
        pytest.skip("needs a daemon it can start with its own environment")
    path = tmp_path / "sources.toml"
    path.write_text(bad)
    data = tmp_path / "d"
    data.mkdir()
    argv = harness._argv(
        spec,
        {
            "port": str(harness.free_port()),
            "data_dir": str(data),
            "source_url": "http://127.0.0.1:9",
            "source_flavor": "prometheus",
        },
    )
    env = harness._clean_env({"TN_SOURCES_FILE": str(path)}, data)
    proc = subprocess.run(argv, env=env, capture_output=True, text=True, timeout=60, check=False)
    out = proc.stdout + proc.stderr
    assert proc.returncode != 0, out
    assert str(path) in out, out
    assert "panicked" not in out, out
