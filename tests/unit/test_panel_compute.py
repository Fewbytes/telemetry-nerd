"""Render core vs opt-in compute features of a panel payload (card t2e5.7; spec
design-docs/ui-layer-and-compute-server.md 4.3)."""

import asyncio
import json

import pytest
from mcp import Client
from starlette.testclient import TestClient

from telemetry_nerd.api.app import create_app
from telemetry_nerd.config import Settings
from telemetry_nerd.core.panel_compute import (
    FEATURES,
    ComputeUnavailable,
    parse_features,
    recorded,
    show_features,
)
from telemetry_nerd.devtools.synthetic import periodic_buckets
from telemetry_nerd.mcp.server import build_mcp
from telemetry_nerd.model.time import TimeRange

from .fakes import make_service

M, DAY = 60_000, 86_400_000
CORE_KEYS = {"kind", "panel", "dataset", "effective_step_ms", "series", "bucket_state",
             "bucket_state_more", "located", "caveats", "index", "overlays"}  # fmt: skip


async def _ds(svc, expr="up"):
    return (await svc.query(expr, start="now-2h", end="now-1h"))["dataset"]


def _filter_panel(svc) -> str:
    """A panel drawn from filter(): its series are the filter's output."""
    r = periodic_buckets(0, 4 * DAY, M, [(5 * M, 3, None), (DAY, 5, None)], noise=1, seed=1)
    d = svc.datasets.put(
        source="default", expr="queue_depth", rng=TimeRange(0, 4 * DAY), step_ms=M,
        resolution_ms=15_000, result=r, representation="bucket_agg",
    ).id  # fmt: skip
    f = svc.filter(d, "lowpass", "1h", "trend")["dataset"]
    return svc.show(f, "What is the trend?").panel.id


def _agent_only(svc):
    svc.compute = None  # what TN_COMPUTE=off wires: no compute attached
    return svc


# the opt-in field -----------------------------------------------------------------------------


def test_parse_features():
    assert parse_features(None) is None  # not given: the panel's own opt-ins
    assert parse_features("none") == frozenset() == parse_features("")
    assert parse_features("marginal, normal") == {"marginal", "normal"}
    assert parse_features(["filter"]) == {"filter"}
    with pytest.raises(ValueError, match="unknown compute feature 'forecast'"):
        parse_features("forecast")


def test_show_opts_in_to_the_normal_band_only():
    assert show_features(None) == frozenset()
    assert show_features(["normal"]) == {"normal"}
    with pytest.raises(ValueError, match="marginal: use show_marginal"):
        show_features(["marginal"])


def test_features_are_recorded_on_the_spec():
    line = {"layers": [{"mark": "line+envelope"}]}
    assert recorded(line) == frozenset()
    assert recorded({**line, "overlays": {"normal": True}}) == {"normal"}
    assert recorded({**line, "marginal": {"reference": "week"}}) == {"marginal"}
    assert recorded({"layers": [{"mark": "spc"}]}) == {"analysis"}
    assert set(FEATURES) == {"marginal", "filter", "normal", "analysis"}


# defaults: no opt-in, no compute --------------------------------------------------------------


async def test_plain_show_has_no_compute_features(tmp_path):
    svc = make_service(tmp_path)
    pid = svc.show(await _ds(svc), "Is it up?").panel.id
    assert svc.workspace.get_panel(pid).spec["overlays"]["normal"] is False
    out = svc.panel_data(pid, 800)
    assert out["compute"] == [] and out["marginal"] is None
    assert CORE_KEYS <= out.keys()
    normal = out["overlays"]["normal"]
    # compute is attached, so the band can be switched on; it carries no data until then
    assert normal["available"] is True and "series" not in normal


async def test_show_with_compute_normal_records_the_opt_in(tmp_path):
    svc = make_service(tmp_path)
    pid = svc.show(await _ds(svc), "Is it up?", compute=["normal"]).panel.id
    assert svc.workspace.get_panel(pid).spec["overlays"]["normal"] is True
    assert svc.panel_data(pid, 800)["compute"] == ["normal"]
    # the reader may still ask for the render core alone
    core = svc.panel_data(pid, 800, compute=frozenset())
    assert core["compute"] == [] and "series" not in core["overlays"]["normal"]


async def test_normal_on_a_non_line_panel_is_a_warning_not_a_silent_drop(tmp_path):
    svc = make_service(tmp_path)
    f = svc.workspace.get_panel(_filter_panel(svc)).dataset_ids[0]
    res = svc.show(f, "Is the trend normal?", compute=["normal"])
    assert any(i.rule == "compute_not_applied" for i in res.issues)
    assert res.panel.spec["overlays"]["normal"] is False


async def test_a_compute_only_panel_has_no_render_core_form(tmp_path):
    svc = make_service(tmp_path)
    pid = _filter_panel(svc)
    assert svc.panel_data(pid, 800)["compute"] == ["filter"]
    with pytest.raises(ValueError, match="compute_required"):
        svc.panel_data(pid, 800, compute=frozenset())


# agent-only mode: every opt-in refused, never drawn plain instead -----------------------------


async def test_agent_only_draws_the_plain_chart(tmp_path):
    svc = _agent_only(make_service(tmp_path))
    pid = svc.show(await _ds(svc), "Is it up?").panel.id
    out = svc.panel_data(pid, 800)
    assert out["compute"] == [] and out["series"]
    assert out["overlays"]["normal"] == {
        "available": False,
        "reason": "no compute server attached: the normal band is a compute feature",
    }


async def test_agent_only_refuses_every_opt_in(tmp_path):
    svc = _agent_only(make_service(tmp_path))
    ds = await _ds(svc)
    with pytest.raises(ComputeUnavailable, match=r"^compute_unavailable: normal needs a compute"):
        svc.show(ds, "q?", compute=["normal"])
    with pytest.raises(ComputeUnavailable, match="show it with mark auto"):
        svc.show(ds, "q?", mark="spc")
    pid = svc.show(ds, "q?").panel.id
    with pytest.raises(ComputeUnavailable, match="marginal"):
        await svc.set_marginal(pid, "previous", "user")
    with pytest.raises(ComputeUnavailable, match="leave the normal band off"):
        await svc.set_overlays(pid, "user", normal=True)
    with pytest.raises(ComputeUnavailable, match="filter"):
        svc.filter(ds, "lowpass", "10m", "trend")


async def test_a_stored_opt_in_without_compute_fails_loudly(tmp_path):
    svc = make_service(tmp_path)
    pid = svc.show(await _ds(svc), "q?", compute=["normal"]).panel.id
    _agent_only(svc)
    with pytest.raises(ComputeUnavailable, match="read it with compute=none") as e:
        svc.panel_data(pid, 800)
    assert e.value.features == ["normal"] and e.value.code == "compute_unavailable"
    assert svc.panel_data(pid, 800, compute=frozenset())["compute"] == []


# HTTP and MCP ----------------------------------------------------------------------------------


def test_http_panel_data_compute_param(tmp_path):
    svc = make_service(tmp_path)
    ds = asyncio.run(_ds(svc))
    pid = svc.show(ds, "q?", compute=["normal"]).panel.id
    with TestClient(create_app(svc, allowed_hosts=["testserver"])) as c:
        assert c.get(f"/api/panels/{pid}/data").json()["compute"] == ["normal"]
        assert c.get(f"/api/panels/{pid}/data?compute=none").json()["compute"] == []
        bad = c.get(f"/api/panels/{pid}/data?compute=forecast")
        assert bad.status_code == 400 and "unknown compute feature" in bad.json()["error"]
        _agent_only(svc)
        r = c.get(f"/api/panels/{pid}/data")
        assert r.status_code == 409
        assert r.json()["code"] == "compute_unavailable" and r.json()["features"] == ["normal"]
        assert c.get(f"/api/panels/{pid}/data?compute=none").status_code == 200


def test_http_show_takes_compute(tmp_path):
    svc = make_service(tmp_path)
    ds = asyncio.run(_ds(svc))
    with TestClient(create_app(svc, allowed_hosts=["testserver"])) as c:
        r = c.post("/api/show", json={"dataset": ds, "question": "q?", "compute": ["normal"]})
        assert r.status_code == 200, r.text
        assert r.json()["panel"]["spec"]["overlays"]["normal"] is True
        bad = c.post("/api/show", json={"dataset": ds, "question": "q?", "compute": "normal"})
        assert bad.status_code == 400


async def test_mcp_show_compute(tmp_path):
    svc = make_service(tmp_path)
    ds = await _ds(svc)
    async with Client(build_mcp(svc, "http://x")) as c:
        ok = await c.call_tool("show", {"dataset": ds, "question": "q?", "compute": ["normal"]})
        assert not ok.is_error
        pid = json.loads(ok.content[0].text)["panel"]
        assert svc.workspace.get_panel(pid).spec["overlays"]["normal"] is True
        _agent_only(svc)
        r = await c.call_tool("show", {"dataset": ds, "question": "q?", "compute": ["normal"]})
        assert r.is_error and "compute_unavailable: normal" in r.content[0].text


def test_tn_compute_setting(monkeypatch):
    monkeypatch.setenv("TN_COMPUTE", "off")
    assert Settings.from_env().compute is False
    monkeypatch.setenv("TN_COMPUTE", "on")
    assert Settings.from_env().compute is True
    monkeypatch.setenv("TN_COMPUTE", "maybe")
    with pytest.raises(ValueError, match="TN_COMPUTE"):
        Settings.from_env()
