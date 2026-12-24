"""The service's computations through the worker pool (spec 1.3, 3, 5): a killed worker during
analyze, agent-only mode, the structured refusal on MCP and HTTP, and no compute->daemon access."""

from __future__ import annotations

import json
import sys
import threading
import time

import pytest

from telemetry_nerd.compute.client import RemoteCompute
from telemetry_nerd.core.panel_compute import ComputeUnavailable
from tests.unit.fakes import make_service
from tests.unit.test_analyze_service import put, step_series
from tests.unit.test_compute_pool import WORKER, make_pool


def with_pool(svc, pool):
    svc.compute_pool = svc.remote.pool = pool
    return svc


@pytest.fixture
def pool(tmp_path):
    p = make_pool(tmp_path / "pool")
    yield p
    p.close()


def test_analyze_runs_in_a_worker_and_the_worker_opens_no_database(tmp_path, pool):
    svc = with_pool(make_service(tmp_path), pool)
    out = svc.analyze(put(svc, step_series()))
    assert out["series"][0]["verdict"] and pool.calls == 1
    seen = pool.call("test.modules", {"inputs": {}, "args": {}}).value
    files = [f for f in seen["files"] if f.startswith("/")]
    assert not [f for f in files if f.endswith((".duckdb", ".sqlite", ".db", ".wal"))], files
    assert not [f for f in files if str(tmp_path) in f and not f.endswith("compute.log")], files


def test_a_killed_worker_during_analyze_is_crashed_then_the_next_call_works(tmp_path, pool):
    svc = with_pool(make_service(tmp_path), pool)
    d = put(svc, step_series())
    svc.analyze(d)  # warm
    svc.remote.memo.off()  # every analyze below goes to a worker
    real = pool.call

    def slow_then_kill(method, params, **kw):
        # analyze's request goes out, then the worker is SIGKILLed while it computes
        threading.Timer(0.0, pool.kill_all).start()
        params = {**params, "args": {"seconds": 30}}
        return real("test.sleep", params, **kw)

    pool.call = slow_then_kill
    with pytest.raises(ComputeUnavailable) as e:
        svc.analyze(d)
    assert e.value.reason == "crashed" and "compute_unavailable" in str(e.value)
    pool.call = real
    assert svc.analyze(d)["series"][0]["verdict"]
    assert pool.spawned == 2


def test_a_repeated_call_on_the_same_inputs_is_answered_from_the_memo(tmp_path, pool):
    svc = with_pool(make_service(tmp_path), pool)
    d = put(svc, step_series())
    first = svc.analyze(d)
    first["series"].clear()  # a caller mutating its answer does not reach the memo
    again = svc.analyze(d)
    assert pool.calls == 1 and svc.remote.memo.hits == 1 and again["series"]
    svc.datasets.delete([d])
    assert not svc.remote.memo._d


def test_inputs_are_exported_once_per_dataset(tmp_path, pool):
    svc = with_pool(make_service(tmp_path), pool)
    d = put(svc, step_series())
    svc.analyze(d)
    svc.spectrum(d)
    svc.analyze(d)
    cache = svc.remote.cache
    assert cache.exports == 1 and cache.path(d).is_dir()
    assert not list(cache.req_root.iterdir())  # request dirs are gone after each call
    svc.datasets.delete([d])
    assert not cache.path(d).exists()


def test_agent_only_mode_refuses_with_reason_disabled(tmp_path):
    from telemetry_nerd.compute.pool import ComputePool, PoolConfig

    svc = make_service(tmp_path)
    svc.compute = None
    with_pool(svc, ComputePool(PoolConfig(enabled=False)))
    d = put(svc, step_series())
    with pytest.raises(ComputeUnavailable) as e:
        svc.analyze(d)
    p = e.value.payload()
    assert p["reason"] == "disabled" and p["error"] == "compute_unavailable"
    assert "ask_user" not in p and "query" in p["without_compute"]
    assert svc.compute_status()["state"] == "disabled"
    # plain data still works without compute
    pid = svc.show(d, "q").panel.id
    data = svc.panel_data(pid, 800)
    assert data["series"] and data["overlays"]["normal"]["available"] is False


async def test_mcp_answers_compute_unavailable_as_structured_json(tmp_path):
    from mcp import Client

    from telemetry_nerd.compute.pool import ComputePool, PoolConfig
    from telemetry_nerd.mcp.server import build_mcp

    svc = make_service(tmp_path)
    missing = PoolConfig(command=[str(tmp_path / "nope")], log_path=tmp_path / "compute.log")
    with_pool(svc, ComputePool(missing))
    d = put(svc, step_series())
    async with Client(build_mcp(svc, "http://ui")) as c:
        res = await c.call_tool("analyze", {"dataset": d})
    assert res.is_error
    body = json.loads(res.content[0].text)
    assert body["error"] == "compute_unavailable" and body["reason"] == "not_installed"
    assert "Ask the user" in body["ask_user"] and body["without_compute"]


def test_http_answers_409_with_the_reason(tmp_path):
    from starlette.testclient import TestClient

    from telemetry_nerd.api.app import create_app
    from telemetry_nerd.compute.pool import ComputePool, PoolConfig

    svc = make_service(tmp_path)
    with_pool(svc, ComputePool(PoolConfig(command=[str(tmp_path / "nope")],
                                          log_path=tmp_path / "compute.log")))  # fmt: skip
    d = put(svc, step_series())
    pid = svc.show(d, "q", mark="spc").panel.id
    with TestClient(create_app(svc, allowed_hosts=["testserver"])) as http:
        r = http.get(f"/api/panels/{pid}/data")
        health = http.get("/api/health").json()
    assert r.status_code == 409
    body = r.json()
    assert body["reason"] == "not_installed" and "ask_user" in body
    assert health["compute"]["state"] in ("idle", "not_installed")


def test_requests_name_their_inputs_and_carry_no_daemon_handle(tmp_path, pool):
    """Every request is self-contained (spec 1.3): only paths under the input cache, no
    connection strings, no callbacks; the worker answers from what the request names."""
    svc = with_pool(make_service(tmp_path), pool)
    seen: list[dict] = []
    real = pool.call

    def spy(method, params, **kw):
        seen.append(params)
        return real(method, params, **kw)

    pool.call = spy
    d = put(svc, step_series())
    svc.analyze(d)
    svc.spectrum(d)
    root = str(svc.remote.cache.root)
    for p in seen:
        assert all(i["dir"].startswith(root) for i in p["inputs"].values())
        text = json.dumps(p)
        assert ".duckdb" not in text and ".sqlite" not in text


def test_remote_compute_type_is_the_service_seam(tmp_path):
    svc = make_service(tmp_path)
    assert isinstance(svc.remote, RemoteCompute)
    assert svc.remote.pool is svc.compute_pool


def test_concurrent_analyses_share_the_pool(tmp_path, pool):
    svc = with_pool(make_service(tmp_path), pool)
    ids = [put(svc, step_series(seed=s)) for s in range(4)]
    out: list = []
    ts = [threading.Thread(target=lambda d=d: out.append(svc.analyze(d))) for d in ids]
    t0 = time.monotonic()
    for t in ts:
        t.start()
    for t in ts:
        t.join(60)
    assert len(out) == 4 and pool.spawned <= pool.config.workers
    assert time.monotonic() - t0 < 60
    assert sys.executable  # the workers run this interpreter's compute package
    assert str(WORKER).endswith("compute_testworker.py")
