"""Vectors for the Rust Grafana/Kibana discovery port: what the Python front doors request and
answer for recorded and hand-written responses.

Run from the repo root: uv run python rust/tn-sources/tests/fixtures/gen/front_door_vectors.py \
    rust/tn-sources/tests/fixtures
"""

from __future__ import annotations

import asyncio
import sys
from pathlib import Path

import httpx
import orjson

from telemetry_nerd.sources.base import SourceError
from telemetry_nerd.sources.grafana import discover_datasources, probe_backend
from telemetry_nerd.sources.kibana import discover_index_patterns
from telemetry_nerd.sources.replay import ReplayTransport
from telemetry_nerd.sources.spec import AuthRef

OUT = Path(sys.argv[1])
GRAFANA = Path("tests/fixtures/grafana")
BASE = "http://front.test"


class Recorder:
    def __init__(self, inner):
        self.inner = inner
        self.exchanges: list[dict] = []

    async def handle_async_request(self, request: httpx.Request) -> httpx.Response:
        resp = await self.inner.handle_async_request(request)
        await resp.aread()
        self.exchanges.append({
            "method": request.method, "path": request.url.path,
            "query": [[k, v] for k, v in request.url.params.multi_items()],
            "headers": {k: request.headers.get(k) for k in ("authorization", "kbn-xsrf")},
            "status": resp.status_code, "response": resp.text,
        })  # fmt: skip
        return resp


class Mock(httpx.AsyncBaseTransport):
    def __init__(self, fn):
        self.fn = fn

    async def handle_async_request(self, request):
        return self.fn(request)


class Rebase(httpx.AsyncBaseTransport):
    """Replay a recorded Grafana fixture regardless of the host asked."""

    def __init__(self, directory):
        self.inner = ReplayTransport(directory)

    async def handle_async_request(self, request):
        return await self.inner.handle_async_request(request)


def err(e: Exception) -> dict:
    return {"error": {"class": type(e).__name__, "message": str(e), "hint": e.hint}}


async def case(name, transport, call):
    rec = Recorder(transport)
    client = httpx.AsyncClient(transport=rec)
    try:
        got = {"ok": await call(client)}
    except SourceError as e:
        got = err(e)
    return {"name": name, "result": got, "exchanges": rec.exchanges}


def ds_list(items):
    return [d.describe() for d in items]


async def main() -> None:
    env = {"GRAFANA_TOKEN": "gtok"}
    auth = AuthRef(env="GRAFANA_TOKEN", scheme="bearer")
    api_list = [
        {"uid": "p1", "name": "zeta", "type": "prometheus", "isDefault": True,
         "jsonData": {"prometheusType": "Mimir"}},
        {"uid": "e1", "name": "alpha-es", "type": "elasticsearch",
         "jsonData": {"database": "logs-*", "timeField": "@timestamp"}},
        {"uid": "", "name": "--Mixed--", "type": "datasource"},
        {"uid": 7, "name": 42, "type": "loki", "jsonData": "x"},
        "not a dict",
    ]  # fmt: skip
    grafana_cases = [
        ("grafana_play", Rebase(GRAFANA / "play"), lambda c: _ds(BASE, None, c)),
        ("grafana_wikimedia", Rebase(GRAFANA / "wikimedia"), lambda c: _ds(BASE + "/", None, c)),
        ("grafana_api_auth", Mock(lambda r: httpx.Response(200, json=api_list)),
         lambda c: _ds(BASE, auth, c, env)),
        ("grafana_api_oauth", Mock(lambda r: httpx.Response(200, json=api_list)),
         lambda c: _ds(BASE, None, c, oauth_headers={"Authorization": "Bearer AT0"})),
        ("grafana_api_not_list", Mock(lambda r: httpx.Response(200, json={"a": 1})),
         lambda c: _ds(BASE, auth, c, env)),
        ("grafana_settings_no_map", Mock(lambda r: httpx.Response(200, json={"a": 1})),
         lambda c: _ds(BASE, None, c)),
        ("grafana_404", Mock(lambda r: httpx.Response(404)), lambda c: _ds(BASE, None, c)),
        ("grafana_403", Mock(lambda r: httpx.Response(403)), lambda c: _ds(BASE, None, c)),
        ("grafana_non_json", Mock(lambda r: httpx.Response(200, text="<html>")),
         lambda c: _ds(BASE, None, c)),
        ("grafana_probe_play", Rebase(GRAFANA / "play"), lambda c: _pb(
            BASE + "/api/datasources/proxy/uid/grafanacloud-prom", c)),
        ("grafana_probe_wikimedia", Rebase(GRAFANA / "wikimedia"), lambda c: _pb(
            BASE + "/api/datasources/proxy/uid/000000026/", c)),
        ("grafana_probe_404", Mock(lambda r: httpx.Response(404)), lambda c: _pb(BASE + "/p", c)),
        ("grafana_probe_vm", Mock(lambda r: httpx.Response(200, json={"status": "success",
         "data": {"version": "1.2"}})), lambda c: _pb(BASE + "/p", c, auth, env)),
        ("grafana_probe_no_data", Mock(lambda r: httpx.Response(200, json=[1])),
         lambda c: _pb(BASE + "/p", c)),
    ]  # fmt: skip
    objects = [
        {"type": "index-pattern", "id": "logs-id",
         "attributes": {"title": "logs-*", "timeFieldName": "@timestamp"}},
        {"type": "index-pattern", "id": "x", "attributes": {"title": "no-tf-*"}},
        {"type": "index-pattern", "id": "", "attributes": {"title": "no-id"}},
        {"type": "index-pattern", "id": "y", "attributes": {"title": ""}},
        {"type": "index-pattern", "id": 5, "attributes": {"title": "a-num", "timeFieldName": ""}},
        {"type": "index-pattern", "id": "z"},
        3,
    ]  # fmt: skip
    kenv = {"KIBANA_TOKEN": "tok"}
    kauth = AuthRef(env="KIBANA_TOKEN", scheme="bearer")
    kibana_cases = [
        ("kibana_ok", Mock(lambda r: httpx.Response(200, json={"page": 1, "saved_objects": objects})),
         lambda c: _kb(BASE + "/", kauth, c, kenv)),
        ("kibana_401", Mock(lambda r: httpx.Response(401)), lambda c: _kb(BASE, None, c)),
        ("kibana_500", Mock(lambda r: httpx.Response(500)), lambda c: _kb(BASE, None, c)),
        ("kibana_non_json", Mock(lambda r: httpx.Response(200, text="<html>not json</html>")),
         lambda c: _kb(BASE, None, c)),
        ("kibana_unexpected", Mock(lambda r: httpx.Response(200, json={"not": "expected"})),
         lambda c: _kb(BASE, None, c)),
    ]  # fmt: skip
    out = [await case(n, t, f) for n, t, f in grafana_cases + kibana_cases]
    (OUT / "front_doors.json").write_bytes(orjson.dumps(out, option=orjson.OPT_INDENT_2))
    print("ok", len(out))


async def _ds(url, auth, client, env=None, oauth_headers=None):
    return ds_list(await discover_datasources(url, auth, client=client, environ=env or {},
                                              oauth_headers=oauth_headers))  # fmt: skip


async def _pb(url, client, auth=None, env=None):
    return list(await probe_backend(url, auth, client=client, environ=env or {}))


async def _kb(url, auth, client, env=None):
    return [p.describe() for p in await discover_index_patterns(url, auth, client=client,
                                                                environ=env or {})]  # fmt: skip


asyncio.run(main())
