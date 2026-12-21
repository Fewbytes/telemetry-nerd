import pyarrow as pa
import pytest

from telemetry_nerd.core.service import auto_step
from telemetry_nerd.model.series import BUCKET_SCHEMA, FetchResult
from telemetry_nerd.model.time import TimeRange
from telemetry_nerd.sources.base import LimitExceeded, SourceError
from tests.unit.fakes import NOW, FakeSource, NonFiniteSource, PartialSource, make_service


def test_auto_step_targets_about_600_buckets():
    assert auto_step(TimeRange(0, 3_600_000), 15_000) == 15_000
    assert auto_step(TimeRange(0, 6 * 3_600_000), 15_000) == 60_000
    assert auto_step(TimeRange(0, 7 * 86_400_000), 15_000) == 1_800_000


def test_auto_step_never_below_resolution():
    assert auto_step(TimeRange(0, 60_000), 30_000) == 30_000


async def test_query_returns_handle_and_compact_summary(tmp_path):
    svc = make_service(tmp_path)
    out = await svc.query("up", start="now-2h", end="now-1h", step="1m")
    assert out["dataset"] == "d1"
    s = out["summary"]
    assert s["series_count"] == 2
    assert s["step"] == "1m"
    assert s["series"][0]["max"] == 2.5  # sorted by max, descending
    assert s["caveats"] == []
    assert len(str(out)) < 2048


async def test_query_flags_settling_and_fake_resolution(tmp_path):
    svc = make_service(tmp_path, FakeSource(resolution_ms=60_000))
    out = await svc.query("up", start="now-10m", end="now", step="15s")
    assert set(out["summary"]["caveats"]) >= {"settling", "fake_resolution"}


async def test_unknown_source_has_hint(tmp_path):
    svc = make_service(tmp_path)
    with pytest.raises(SourceError) as exc:
        await svc.query("up", source="nope")
    assert "default" in (exc.value.hint or "")


async def test_show_infers_unit_from_metric_name_and_persists_it(tmp_path):
    svc = make_service(tmp_path)
    ds = (await svc.query("tn_demo_latency_seconds", start="now-2h", end="now-1h"))["dataset"]
    res = svc.show(ds, "How slow is it?")
    assert res.panel.spec["y"]["unit"] == "s"
    assert res.panel.spec["y"]["unit_provenance"] == "inferred from metric name"
    assert res.issues == []  # no "units" warning when the unit is known
    # the unit is persisted: reloaded from the workspace DB, not just in memory
    assert svc.workspace.get_panel(res.panel.id).spec["y"]["unit"] == "s"


async def test_show_without_inferable_unit_still_warns(tmp_path):
    svc = make_service(tmp_path)
    ds = (await svc.query("up", start="now-2h", end="now-1h"))["dataset"]
    res = svc.show(ds, "Up?")
    assert res.panel.spec["y"]["unit"] is None
    assert [i.rule for i in res.issues] == ["units"]


async def test_show_agent_learned_unit_overrides_inference_and_persists(tmp_path):
    svc = make_service(tmp_path)
    ds = (await svc.query("tn_demo_latency_seconds", start="now-2h", end="now-1h"))["dataset"]
    # lei: the name says seconds, so "ms" contradicts the catalog and is refused...
    with pytest.raises(ValueError, match="multiplied by 1000.*catalog_write"):
        svc.show(ds, "How slow is it?", unit="ms")
    # ...until Claude records what it knows (it read the emitting code), with a basis
    svc.ws.catalog_claim(
        "default", "tn_demo_latency_seconds", "unit", "ms", "claude", "claude",
        confidence=0.9, citation="emitter.go:12",
    )  # fmt: skip
    res = svc.show(ds, "How slow is it?", unit="ms")
    assert res.panel.spec["y"]["unit"] == "ms"
    prov = res.panel.spec["y"]["unit_provenance"]
    assert prov.startswith("provided by claude; agrees with ms")
    assert svc.workspace.get_panel(res.panel.id).spec["y"] == {
        "range_mode": "data",
        "unit": "ms",
        "unit_provenance": prov,
        "label": None,
        "views": [],
        "selected": None,
        "context": None,
        "asserted_bounds": None,
        "asserted_type": None,
    }


async def test_show_creates_panel_and_publishes_event(tmp_path):
    svc = make_service(tmp_path)
    ds = (await svc.query("up", start="now-2h", end="now-1h"))["dataset"]
    q = svc.log.subscribe()  # after query, so dataset.created is not in the queue
    res = svc.show(ds, "Are both instances stable?")
    assert res.panel.id == "p1"
    assert res.panel.dataset_ids == [ds]
    assert [i.rule for i in res.issues] == ["units"]
    ev = q.get_nowait()
    assert (ev["type"], ev["object_id"], ev["actor"]) == ("panel.created", "p1", "claude")


async def test_show_never_draws_spaghetti(tmp_path):
    # over the line budget: members of one group become a fleet, said in a warning (14y;
    # tests/unit/test_series_cut.py has the top-N + others band and the refusals left)
    svc = make_service(tmp_path, FakeSource(n_series=6))
    ds = (await svc.query("up", start="now-2h", end="now-1h"))["dataset"]
    res = svc.show(ds, "Which instance is slow?")
    assert res.panel.spec["layers"][0]["mark"] == "fleet"
    assert "series_budget_fleet" in [i.rule for i in res.issues]


async def test_show_requires_question(tmp_path):
    svc = make_service(tmp_path)
    ds = (await svc.query("up", start="now-2h", end="now-1h"))["dataset"]
    with pytest.raises(ValueError):
        svc.show(ds, " ")


async def test_panel_data_respects_width(tmp_path):
    svc = make_service(tmp_path)
    ds = (await svc.query("up", start="now-6h", end="now-1h", step="15s"))["dataset"]
    # a stated gauge: an undetermined type is never merged (t2e5.6), so LOD needs the type
    panel = svc.show(ds, "Stable?", metric_type="gauge").panel
    data = svc.panel_data(panel.id, width_px=100)
    assert len(data["series"]) == 2
    assert all(len(s["ts"]) <= 101 for s in data["series"])
    assert data["effective_step_ms"] > 15_000
    assert sorted(s["labels"]["instance"] for s in data["series"]) == ["i0", "i1"]
    assert data["dataset"]["expr"] == "up"


async def test_cache_is_keyed_on_source_identity_not_name(tmp_path):
    a = FakeSource(name="same", identity="id-a")
    svc = make_service(tmp_path, a)
    await svc.query("up", start="now-2h", end="now-1h", step="1m")
    calls_a = a.calls
    svc.sources.attach("default", FakeSource(name="same", identity="id-b"))
    await svc.query("up", start="now-2h", end="now-1h", step="1m")
    assert svc.sources["default"].calls > 0
    assert a.calls == calls_a


async def test_partial_fetch_is_flagged_in_summary_and_panel(tmp_path):
    svc = make_service(tmp_path, PartialSource())
    out = await svc.query("up", start="now-2h", end="now-1h", step="1m")
    assert "partial" in out["summary"]["caveats"]
    panel = svc.show(out["dataset"], "q?").panel
    assert "partial" in svc.panel_data(panel.id, 800)["caveats"]


async def test_non_finite_values_flagged(tmp_path):
    svc = make_service(tmp_path, NonFiniteSource())
    out = await svc.query("up", start="now-2h", end="now-1h", step="1m")
    assert "non_finite" in out["summary"]["caveats"]


@pytest.mark.parametrize("step", ["0s", "0ms"])
async def test_zero_step_is_typed_error_with_hint(tmp_path, step):
    svc = make_service(tmp_path)
    with pytest.raises(SourceError) as exc:
        await svc.query("up", start="now-1h", end="now", step=step)
    assert exc.value.hint


async def test_too_many_buckets_is_limit_exceeded_before_any_fetch(tmp_path):
    src = FakeSource()
    svc = make_service(tmp_path, src)
    with pytest.raises(LimitExceeded) as exc:
        await svc.query("up", start="now-30d", end="now", step="1s")
    assert "coarser step" in (exc.value.hint or "")
    assert src.calls == 0


class HoleySource(FakeSource):
    """Series i1 has no samples 2-5 min past each hour (three 1m buckets).

    Fixed by wall-clock position, not by index: the cache fetches whole chunks that start
    before the queried range, so an index-based hole would fall outside it. The tests query
    now-2h..now-1h; NOW (tests.unit.fakes) is 40 min past a whole hour, so that range crosses
    exactly one hour boundary and holds exactly one of these holes, whole (:02-:05 of the hour
    after the range start). Move NOW and the hole may fall outside the range or be cut by its edge."""

    async def fetch(self, expr, rng, step_ms):
        res = await super().fetch(expr, rng, step_ms)
        b = res.buckets.to_pylist()
        sid1 = sorted({r["series_id"] for r in b})[1]
        kept = [
            r
            for r in b
            if not (r["series_id"] == sid1 and 120_000 <= r["ts_ms"] % 3_600_000 < 300_000)
        ]
        return FetchResult(pa.Table.from_pylist(kept, schema=BUCKET_SCHEMA), res.series)


async def test_panel_data_reports_missing_buckets(tmp_path):
    svc = make_service(tmp_path, HoleySource())
    ds = (await svc.query("up", start="now-2h", end="now-1h", step="1m"))["dataset"]
    panel = svc.show(ds, "Holes?").panel
    data = svc.panel_data(panel.id, width_px=2000)
    assert [s["id"] for s in data["bucket_state"]] == [sorted(s["id"] for s in data["series"])[1]]
    [c] = [c for c in data["located"] if c["code"] == "missing_data"]
    assert len(c["where"]["spans"]) == 1
    assert "missing_data" in data["caveats"] and "gaps" not in data["caveats"]
    assert data["bucket_state_more"] == 0


async def test_ratio_panel_is_observed_not_all_unknown(tmp_path):
    svc = make_service(tmp_path)
    for expr, unknown in [("rate(err[5m]) / rate(total[5m])", False), ("a / on(job) b", True)]:
        ds = (await svc.query(expr, start="now-2h", end="now-1h", step="1m"))["dataset"]
        data = svc.panel_data(svc.show(ds, "Ratio?").panel.id, width_px=2000)
        assert ("untrusted_data" in data["caveats"]) is unknown, expr


async def test_clean_panel_has_no_bucket_state(tmp_path):
    svc = make_service(tmp_path)
    ds = (await svc.query("up", start="now-2h", end="now-1h", step="1m"))["dataset"]
    # the type stated, so the only caveats left to find are coverage ones (t2e5.6)
    data = svc.panel_data(svc.show(ds, "Clean?", metric_type="gauge").panel.id, width_px=2000)
    assert data["bucket_state"] == [] and data["located"] == []
    assert data["bucket_state_more"] == 0


class JitterSource(FakeSource):
    """Expected 4 samples per 1m bucket; the real count wobbles 3-4."""

    async def fetch(self, expr, rng, step_ms):
        res = await super().fetch(expr, rng, step_ms)
        b = res.buckets.to_pylist()
        for r in b:
            r["count"] = 3 if (r["ts_ms"] // step_ms) % 3 == 0 else 4
        return FetchResult(pa.Table.from_pylist(b, schema=BUCKET_SCHEMA), res.series)


async def test_jittery_counts_raise_no_missing_data_anywhere(tmp_path):
    svc = make_service(tmp_path, JitterSource())
    out = await svc.query("up", start="now-2h", end="now-1h", step="1m")
    assert "missing_data" not in out["summary"]["caveats"]
    shown = svc.show(out["dataset"], "Jitter?", metric_type="gauge")  # no type caveat (t2e5.6)
    data = svc.panel_data(shown.panel.id, width_px=2000)
    assert "missing_data" not in data["caveats"]
    assert data["bucket_state"] == [] and data["located"] == []


class OldChunkFailsNewChunkEmpty(FakeSource):
    """The only data-bearing chunk fails; the other chunk answers with zero rows."""

    async def fetch(self, expr, rng, step_ms):
        from telemetry_nerd.sources.base import SourceUnavailable

        if rng.start_ms < NOW - 12 * 3_600_000:
            raise SourceUnavailable("store down")
        return FetchResult(
            BUCKET_SCHEMA.empty_table(),
            (await super().fetch(expr, rng, step_ms)).series.slice(0, 0),
        )


async def test_failed_chunk_with_other_chunk_empty_is_untrusted_not_empty(tmp_path):
    svc = make_service(tmp_path, OldChunkFailsNewChunkEmpty())
    out = await svc.query("up", start="now-14h", end="now-1h", step="1m")
    summary = out["summary"]
    assert "empty" in summary["caveats"] and "untrusted_data" in summary["caveats"]
    assert summary["unknown_spans"]
    data = svc.panel_data(svc.show(out["dataset"], "Down?").panel.id, width_px=2000)
    [c] = [c for c in data["located"] if c["code"] == "untrusted_data"]
    assert c["where"]["spans"] and c["where"]["series"] is None
    assert "untrusted_data" in data["caveats"]


class PartialResponseSource(FakeSource):
    """Every chunk comes back with data but the source said it was partial (1h9.12)."""

    async def fetch(self, expr, rng, step_ms):
        res = await super().fetch(expr, rng, step_ms)
        msg = "PartialResponse: store s1 unavailable, results may be incomplete"
        return FetchResult(res.buckets, res.series, failed=((rng.start_ms, rng.end_ms, msg),))


async def test_partial_source_response_is_untrusted_data_with_the_source_message(tmp_path):
    svc = make_service(tmp_path, PartialResponseSource())
    out = await svc.query("up", start="now-2h", end="now-1h", step="1m")
    assert "untrusted_data" in out["summary"]["caveats"]
    assert out["summary"]["series_count"] == 2  # data kept
    data = svc.panel_data(svc.show(out["dataset"], "Partial?").panel.id, width_px=2000)
    [c] = [c for c in data["located"] if c["code"] == "untrusted_data"]
    assert "store s1 unavailable" in c["message"]
    assert "untrusted_data" in data["caveats"]


class NotedSource(FakeSource):
    async def fetch(self, expr, rng, step_ms):
        res = await super().fetch(expr, rng, step_ms)
        return FetchResult(res.buckets, res.series, notes=("PromQL info: odd name",))


async def test_informational_source_warning_is_a_caveat_not_unknown(tmp_path):
    svc = make_service(tmp_path, NotedSource())
    out = await svc.query("up", start="now-2h", end="now-1h", step="1m")
    caveats = out["summary"]["caveats"]
    assert "source_warning:PromQL info: odd name" in caveats
    assert "untrusted_data" not in caveats
