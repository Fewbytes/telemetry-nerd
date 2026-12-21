import pytest

from telemetry_nerd.channel.format import describe_event
from telemetry_nerd.core.events import Event, classify
from tests.unit.fakes import FakeSource, make_service


async def test_default_range_is_used_overridden_and_validated(tmp_path):
    svc = make_service(tmp_path)
    out = await svc.query("rate(node_cpu_seconds_total[5m])")
    meta = svc.datasets.meta(out["dataset"])
    assert meta.end_ms - meta.start_ms == pytest.approx(3600_000, rel=0.05)
    assert svc.get_default_range() == "now-1h"
    with pytest.raises(ValueError):
        svc.set_default_range("not a time")
    for value in ("now", str(svc.clock() + 3_600_000)):
        with pytest.raises(ValueError, match="before now"):
            svc.set_default_range(value)
    assert svc.get_default_range() == "now-1h"  # nothing stored
    svc.set_default_range("now-3h")
    out = await svc.query("rate(node_cpu_seconds_total[5m])")
    meta = svc.datasets.meta(out["dataset"])
    assert meta.end_ms - meta.start_ms == pytest.approx(3 * 3600_000, rel=0.05)
    out = await svc.query("rate(node_cpu_seconds_total[5m])", start="now-1h")
    meta = svc.datasets.meta(out["dataset"])
    assert meta.end_ms - meta.start_ms == pytest.approx(3600_000, rel=0.05)


def test_panel_rescoped_event_class_and_text():
    assert classify("user", "panel.rescoped", {"from": "p1"}) == "ambient"
    assert classify("claude", "panel.rescoped", {"from": "p1"}) == "internal"
    e = Event(1, 0, "user", "panel.rescoped", "p2", "ambient", {"from": "p1"})
    assert describe_event(e) == "user rescoped p1 to p2"


async def test_preview_draws_the_new_range_without_touching_the_panel(tmp_path):
    svc = make_service(tmp_path)
    shown = svc.show((await svc.query("rate(node_cpu_seconds_total[5m])"))["dataset"], "cpu?")
    pid = shown.panel.id
    before = svc.workspace.get_panel(pid)
    out = await svc.preview(pid, "now-3h", "now")
    meta = svc.datasets.meta(out["dataset"])
    assert meta.end_ms - meta.start_ms == pytest.approx(3 * 3600_000, rel=0.05)
    after = svc.workspace.get_panel(pid)
    assert after == before  # untouched: same question, status, spec, dataset_ids
    # bead geje: the preview dataset is unattached to any panel, so the UI needs its own
    # chartable payload (not just the aggregate `summary`) to actually draw it.
    out = await svc.preview(shown.panel.id, "now-3h", "now")
    assert out["series"], "preview should carry at least one series to draw"
    assert all({"id", "ts", "avg", "min", "max", "count"} <= s.keys() for s in out["series"])
    meta = svc.datasets.meta(out["dataset"])
    assert out["start_ms"] == meta.start_ms
    assert out["end_ms"] == meta.end_ms
    assert out["effective_step_ms"] > 0
    narrow = await svc.preview(shown.panel.id, "now-3h", "now", width_px=50)
    wide = await svc.preview(shown.panel.id, "now-3h", "now", width_px=4000)
    assert narrow["effective_step_ms"] >= wide["effective_step_ms"]
    before_seq = svc.log.last_seq
    await svc.preview(shown.panel.id, "now-3h", "now")
    new_events = svc.log.since(before_seq)
    assert all(e.klass == "internal" for e in new_events)


async def test_rescope_an_spc_panel_reuses_its_baseline_only_when_it_still_fits(tmp_path):
    from telemetry_nerd.charts.spec import Window

    svc = make_service(tmp_path)
    d = (await svc.query("rate(node_cpu_seconds_total[5m])", start="now-6h", end="now"))["dataset"]
    meta = svc.datasets.meta(d)
    baseline_start, baseline_end = meta.start_ms, meta.start_ms + meta.step_ms * 3
    shown = svc.show(
        d,
        "spc?",
        mark="spc",
        windows=[Window(start_ms=baseline_start, end_ms=baseline_end)],
    )
    pid = shown.panel.id
    res = await svc.rescope(pid, "now-6h", "now", "user")
    assert res.panel.spec["layers"][0]["mark"] == "spc"
    w = res.panel.spec["layers"][0]["windows"][0]
    assert w["start_ms"] == baseline_start and w["end_ms"] == baseline_end
    with pytest.raises(ValueError, match="baseline"):
        await svc.rescope(pid, "now-10m", "now", "user")  # new range excludes the old baseline


async def test_rescope_refuses_panels_it_cannot_requery(tmp_path):
    svc = make_service(tmp_path)
    d = (await svc.query("rate(node_cpu_seconds_total[5m])"))["dataset"]
    await svc.compare_seasonal(d, cycles=["1d"])
    pid = svc.show(d, "seasonal?", mark="seasonal").panel.id
    with pytest.raises(ValueError, match="rescope_unsupported_for_mark"):
        await svc.rescope(pid, "now-3h", "now", "user")
    from telemetry_nerd.datasets.store import Lineage
    from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA, FetchResult
    from telemetry_nerd.model.time import TimeRange

    # a code output has no source expr to re-query (same refusal reframe() uses)
    code_ds = svc.datasets.put(
        source="default",
        expr="code",
        rng=TimeRange(0, 1000),
        step_ms=1000,
        resolution_ms=1000,
        result=FetchResult(BUCKET_SCHEMA.empty_table(), SERIES_SCHEMA.empty_table()),
        lineage=Lineage(producer={"kind": "code", "node": "n1", "output": "o1"}),
    )
    code_panel = svc.show(code_ds.id, "computed?")
    with pytest.raises(ValueError, match="fixed data"):
        await svc.rescope(code_panel.panel.id, "now-3h", "now", "user")
    p = await _filtered_panel(svc)
    assert p.spec["signal"] is not None  # line+envelope: passes the mark gate
    before = svc.workspace.list_panels()
    with pytest.raises(ValueError, match="rescope_unsupported_for_derived"):
        await svc.rescope(p.id, "now-3h", "now", "user")
    assert svc.workspace.list_panels() == before  # no unfiltered panel slipped in
    with pytest.raises(ValueError, match="rescope_unsupported_for_derived"):
        await svc.preview(p.id, "now-3h", "now")
    d = (await svc.query("queue_depth", start="now-6h", end="now", step="1m"))["dataset"]
    await svc.analyze_reference(d, "previous")
    p = svc.show(d, "shift vs previous?", mark="spc").panel
    assert p.spec["layers"][0]["spc"] is not None and p.spec["layers"][0]["windows"] == []
    before = svc.workspace.list_panels()
    with pytest.raises(ValueError, match="rescope_unsupported_for_spc_reference"):
        await svc.rescope(p.id, "now-3h", "now", "user")
    assert svc.workspace.list_panels() == before


async def _filtered_panel(svc):
    d = (await svc.query("queue_depth", start="now-2d", end="now", step="1m"))["dataset"]
    f = svc.filter(d, "lowpass", "1h", "trend?")["dataset"]
    return svc.show(f, "trend?").panel


async def test_rescope_picks_a_step_for_the_new_range_not_the_old_one(tmp_path):
    svc = make_service(tmp_path)
    d = await svc.query("rate(node_cpu_seconds_total[5m])", start="now-15m", end="now")
    old = svc.datasets.meta(d["dataset"])
    pid = svc.show(d["dataset"], "cpu?").panel.id
    rescoped = (await svc.rescope(pid, "now-7d", "now", "user")).panel.dataset_ids[0]
    previewed = (await svc.preview(pid, "now-7d", "now"))["dataset"]
    for ds in (rescoped, previewed):
        meta = svc.datasets.meta(ds)
        assert meta.step_ms > old.step_ms
        assert (meta.end_ms - meta.start_ms) // meta.step_ms < 5_000  # not ~40k buckets


async def test_rescope_a_fleet_panel_carries_the_panels_options(tmp_path):
    svc = make_service(tmp_path, source=FakeSource(n_series=6))
    d = (await svc.query("rate(node_cpu_seconds_total[5m])"))["dataset"]
    svc.fleets.summary(d, by=["instance"], scale="log")
    pid = svc.show(d, "per-core?", mark="fleet").panel.id
    svc.fleets.summary(d)  # a later fleet() on the same dataset, with default options
    res = await svc.rescope(pid, "now-3h", "now", "user")
    assert res.panel.spec["layers"][0]["fleet"]["by"] == ["instance"]
    assert res.panel.spec["layers"][0]["fleet"]["scale"] == "log"
    svc.fleets.summary(d, by=["instance"], scale="log")  # seed a non-default config
    shown = svc.show(d, "per-core?", mark="fleet", bounds_lo=0, bounds_hi=100)
    pid = shown.panel.id
    res = await svc.rescope(pid, "now-3h", "now", "user")
    assert res.panel.id != pid
    assert res.panel.spec["layers"][0]["mark"] == "fleet"
    new_cfg = svc.fleets.last_config(res.panel.dataset_ids[0])
    assert new_cfg["by"] == ["instance"]
    assert new_cfg["scale"] == "log"


async def test_rescope_makes_a_new_panel_carrying_the_old_ones_settings(tmp_path):
    svc = make_service(tmp_path)
    d = (await svc.query("rate(node_cpu_seconds_total[5m])"))["dataset"]
    pid = svc.show(
        d, "cpu?", unit="ratio", mark="line+envelope", quantiles=[0.5, 0.99],
        bounds_lo=0, bounds_hi=100,
    ).panel.id  # fmt: skip
    before = svc.workspace.get_panel(pid)
    before_seq = svc.log.last_seq
    res = await svc.rescope(pid, "now-3h", "now", "user")
    spec = res.panel.spec
    assert spec["y"]["unit"] == "ratio"
    assert spec["y"]["unit_provenance"].startswith("provided by")
    assert spec["y"]["asserted_bounds"] == {"lo": 0, "hi": 100, "by": "claude"}
    assert spec["layers"][0]["quantiles"] == [0.5, 0.99]
    assert res.panel.id != pid
    assert svc.workspace.get_panel(pid) == before
    meta = svc.datasets.meta(res.panel.dataset_ids[0])
    assert meta.end_ms - meta.start_ms == pytest.approx(3 * 3600_000, rel=0.05)
    assert res.panel.spec["auto"]["transform"] == "rescope"
    assert res.panel.spec["auto"]["source_dataset"] == before.dataset_ids[0]
    assert "rescoped from" in res.panel.spec["auto"]["reason"]
    [e] = [e for e in svc.log.since(before_seq) if e.type == "panel.rescoped"]
    assert e.object_id == res.panel.id and e.payload["from"] == pid
    # the rescoped panel records its y context like every new time panel
    mem = svc.show((await svc.query("node_memory_MemAvailable_bytes"))["dataset"], "mem?").panel
    res = await svc.rescope(mem.id, "now-3h", "now", "user")
    assert svc.workspace.get_panel(res.panel.id).spec["y"]["context"] is not None


async def test_mcp_query_without_start_uses_the_workspace_default_range(tmp_path):
    import json

    from mcp import Client

    from telemetry_nerd.mcp.server import build_mcp

    svc = make_service(tmp_path)
    svc.set_default_range("now-3h")
    async with Client(build_mcp(svc, "http://x")) as c:
        res = await c.call_tool("query", {"expr": "rate(node_cpu_seconds_total[5m])"})
        assert not res.is_error
    meta = svc.datasets.meta(json.loads(res.content[0].text)["dataset"])
    assert meta.end_ms - meta.start_ms == pytest.approx(3 * 3600_000, rel=0.05)
