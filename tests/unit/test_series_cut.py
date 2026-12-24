"""Over the line budget, show() chooses and says so instead of refusing (14y).

Shapes from the payment-failure live run (tests/fixtures/evals/payment-failure.live-sonnet-4.*):
`sum by (service_name) (rate(traces_span_metrics_calls_total{status_code="STATUS_CODE_ERROR"}
[1m]))` held 7 services and show() refused it with series_budget; Claude had to re-query."""

import json
import math
from types import SimpleNamespace

import polars as pl
import pytest

from telemetry_nerd.analysis.profile import RangeStats
from telemetry_nerd.charts.series_cut import OTHERS_ID, fold, member_label, rank, split
from telemetry_nerd.charts.spec import LINE_SERIES_BUDGET, Reference
from telemetry_nerd.core.service import ChartRejected
from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA, FetchResult, labels_json
from telemetry_nerd.model.series import series_id as sid_of

from .fakes import FakeSource, make_service

SERVICES = ["checkout", "payment", "frontend", "cart", "ad", "email", "shipping"]
ERRORING = {"checkout": 6.0, "payment": 5.0, "frontend": 4.0}  # peak error rate in the incident


class ServicesSource(FakeSource):
    """One series per service: flat near zero, the erroring ones step up mid-range."""

    def __init__(self, services=SERVICES, label="service_name", **kw):
        super().__init__(**kw)
        self.services, self.label = services, label

    async def fetch(self, expr, rng, step_ms):
        ts = list(range(rng.start_ms, rng.end_ms + 1, step_ms))
        labels = [{self.label: s} for s in self.services]
        sids = [sid_of(self.name, lb) for lb in labels]
        mid = ts[len(ts) // 2]
        rows = [
            (t, sid, ERRORING.get(s, 0.0) if t >= mid else 0.01 * k)
            for k, (s, sid) in enumerate(zip(self.services, sids, strict=True))
            for t in ts
        ]
        n = len(rows)
        buckets = pl.DataFrame({"ts_ms": [r[0] for r in rows], "series_id": [r[1] for r in rows],
                            "avg": [r[2] for r in rows], "min": [r[2] for r in rows],
                            "max": [r[2] for r in rows], "count": [1] * n},
                           schema=BUCKET_SCHEMA)  # fmt: skip
        series = pl.DataFrame({"series_id": sids, "labels": [labels_json(lb) for lb in labels]},
                          schema=SERIES_SCHEMA)  # fmt: skip
        return FetchResult(buckets, series)


async def test_services_over_budget_draw_top_lines_and_an_others_band(tmp_path):
    svc = make_service(tmp_path, ServicesSource())
    q = await svc.query(
        'sum by (service_name) (rate(traces_span_metrics_calls_total{status_code="STATUS_CODE_ER'
        'ROR"}[1m]))', start="now-2h", end="now-1h", step="1m",
    )  # fmt: skip
    res = svc.show(q["dataset"], "Which services emit error spans, and when?")
    layer = res.panel.spec["layers"][0]
    assert layer["mark"] == "line+envelope"  # services are not members of one fleet
    top = layer["top"]
    assert len(top["keep"]) == LINE_SERIES_BUDGET - 1 and top["total"] == 7
    # the three erroring services stand out and are kept
    _, result = svc.datasets.get(q["dataset"])
    lbl = {r["series_id"]: json.loads(r["labels"]) for r in result.series.to_dicts()}
    kept = [lbl[s]["service_name"] for s in top["keep"]]
    assert set(ERRORING) <= set(kept)
    # stated, never silent: the warning names what was summarised
    (cut,) = [i for i in res.issues if i.rule == "series_cut"]
    others = [s for s in SERVICES if s not in kept]
    assert "7 series exceed the line budget (5)" in cut.message
    assert all(s in cut.message for s in others) and "'others' band" in cut.message
    # the panel: kept lines + one others row; the note on the panel says the same
    data = svc.panel_data(res.panel.id, width_px=800)
    ids = [s["id"] for s in data["series"]]
    assert ids[:-1] == top["keep"] and ids[-1] == OTHERS_ID
    band = data["series"][-1]
    assert band["summary"]["members"] == len(others) and band["summary"]["line"] == "median"
    assert set(band["reporting"]) == {len(others)}
    note = next(c for c in data["located"] if c["code"] == "series_cut")
    assert all(s in note["message"] for s in others)


async def test_members_switch_to_the_fleet_view_unless_lines_asked_for_and_never_pool_pctiles(
    tmp_path,
):
    svc = make_service(tmp_path, FakeSource(n_series=8))
    ds = (await svc.query("up", start="now-2h", end="now-1h"))["dataset"]
    res = svc.show(ds, "Which instance is slow?")
    assert res.panel.spec["layers"][0]["mark"] == "fleet"
    (w,) = [i for i in res.issues if i.rule == "series_budget_fleet"]
    assert "8 series" in w.message and "instance" in w.message and f"fleet({ds})" in w.message
    assert svc.panel_data(res.panel.id, width_px=800)["kind"] == "fleet"
    # explicit lines over the budget cut instead of switching to the fleet view
    res = svc.show(ds, "Which instance is slow?", mark="line+envelope")
    assert res.panel.spec["layers"][0]["top"]["total"] == 8
    assert [i.rule for i in res.issues if i.rule.startswith("series")] == ["series_cut"]
    # percentiles are never pooled into a band
    src = FakeSource(n_series=7, values={"histogram_count": 250.0, "histogram_quantile": 0.4})
    (tmp_path / "pct").mkdir()
    svc = make_service(tmp_path / "pct", src)
    q = "histogram_quantile(0.95, sum by (le, instance) (rate(lat_bucket[5m])))"
    ds = (await svc.query(q, "now-2h", "now-1h", step="1m"))["dataset"]
    with pytest.raises(ChartRejected) as exc:
        svc.show(ds, "Which instance is slow?")
    assert exc.value.issues[0].rule == "series_budget"


def test_member_label_rank_and_split():
    pods = [{"pod": f"p{k}", "service": "checkout"} for k in range(6)]
    assert member_label(pods) == "pod"
    assert member_label([{"service_name": s} for s in SERVICES]) is None
    assert member_label([{**p, "__name__": f"m{k}"} for k, p in enumerate(pods)]) is None
    assert member_label([{"pod": "a", "code": "500"}, {"pod": "b", "code": "200"}]) is None
    # rank puts outstanding series first and empty ones last
    rows = [(t, s, v) for t in (1, 2, 3) for s, v in (("a", 1.0), ("b", 1.1), ("c", 9.0))]
    rows.append((1, "d", math.nan))
    t = pl.DataFrame({"ts_ms": [r[0] for r in rows], "series_id": [r[1] for r in rows],
                  "avg": [r[2] for r in rows]})  # fmt: skip
    assert rank(t, ["a", "b", "c", "d"]) == ["c", "a", "b", "d"]
    # split summarises every other series into one band
    mk = lambda i, vals: {"id": i, "labels": {}, "ts": [1, 2], "avg": vals, "min": vals,
                          "max": vals, "count": [1, 1]}  # fmt: skip
    rows = [mk("a", [5.0, 6.0]), mk("b", [1.0, None]), mk("c", [3.0, 2.0]), mk("d", [2.0, 4.0])]
    out = split(rows, ["a"], ["b", "c", "d"])
    assert [r["id"] for r in out] == ["a", OTHERS_ID]
    o = out[1]
    assert o["avg"] == [2.0, 3.0] and o["min"] == [1.0, 2.0] and o["max"] == [3.0, 4.0]
    assert o["reporting"] == [3, 2] and o["summary"]["members"] == 3


def test_fold_summarises_buckets_as_split_does():
    rows = [(1, "a", 5.0, 1), (1, "b", 1.0, 2), (1, "c", 3.0, 1), (1, "d", 2.0, 1),
            (2, "a", 6.0, 1), (2, "b", math.nan, 0), (2, "c", 2.0, 1), (2, "d", 4.0, 3)]  # fmt: skip
    t = pl.DataFrame({"ts_ms": [r[0] for r in rows], "series_id": [r[1] for r in rows],
                  "avg": [r[2] for r in rows], "min": [r[2] - 1 for r in rows],
                  "max": [r[2] + 1 for r in rows], "count": [r[3] for r in rows]},
                 schema=BUCKET_SCHEMA)  # fmt: skip
    out = fold(t, ["a"])
    assert out.schema == BUCKET_SCHEMA
    o = {r["ts_ms"]: r for r in out.to_dicts() if r["series_id"] == OTHERS_ID}
    assert [o[1]["avg"], o[2]["avg"]] == [2.0, 3.0]  # median, the NaN left out
    assert [o[1]["min"], o[2]["max"]] == [0.0, 5.0] and [o[1]["count"], o[2]["count"]] == [4, 4]
    assert [r["avg"] for r in out.to_dicts() if r["series_id"] == "a"] == [5.0, 6.0]
    assert fold(t, ["a", "b", "c", "d"]) is t  # nothing to fold


async def test_others_band_gets_ghost_and_indexed_baselines_but_no_normal_band(tmp_path):
    """qas7: the last-week ghost and the indexed baselines of the "others" row are the same
    statistic of the same members; the per-series normal band is not drawn for it, and said."""
    svc = make_service(tmp_path, ServicesSource())
    q = await svc.query("sum by (service_name) (rate(errors_total[1m]))",
                        start="now-2h", end="now-1h", step="1m")  # fmt: skip
    res = svc.show(q["dataset"], "Which services error?", compute=["normal"])
    pid = res.panel.id
    keep = res.panel.spec["layers"][0]["top"]["keep"]
    await svc.set_overlays(pid, "user", ghost=True)
    data = svc.panel_data(pid, width_px=800)
    ghost = {g["id"]: g for g in data["overlays"]["ghost"]["series"]}
    assert set(ghost) == {*keep, OTHERS_ID}
    others = next(s for s in data["series"] if s["id"] == OTHERS_ID)
    # the same source a week back: the others' median then equals their median now here
    assert ghost[OTHERS_ID]["ts"] == others["ts"] and ghost[OTHERS_ID]["avg"] == others["avg"]
    # indexed to the window mean: the others band has a baseline, the mean of its median line
    svc.ws.select_y_view(pid, "user", mode="indexed", baseline="window")
    ix = svc.panel_data(pid, width_px=800)["index"]
    assert set(ix["values"]) == {*keep, OTHERS_ID}
    meds = [v for v in others["avg"] if v is not None]
    assert ix["values"][OTHERS_ID] == pytest.approx(sum(meds) / len(meds))
    assert "'others' band: the mean of its median line" in ix["label"]
    # indexed to last week: the others row of the reference is folded the same way
    ref = svc.workspace.get_panel(pid).spec["references"]["week"]
    p = svc.ws.select_y_view(pid, "user", mode="indexed", baseline="week",
                             reference=Reference.model_validate(ref))  # fmt: skip
    assert p.spec["y"]["selected"]["baseline"] == "week"
    ix = svc.panel_data(pid, width_px=800)["index"]
    assert OTHERS_ID in {r["id"] for r in ix["series"]} and "same series then" in ix["label"]
    # the normal band: drawn per kept series, none for the others band, and the panel says so
    _, result = svc.datasets.get(q["dataset"])
    rng = RangeStats(n=10, p005=0.0, p995=1.0, envelope_lo=0.0, envelope_hi=1.0)
    prof = [SimpleNamespace(labels=json.loads(r["labels"]), seasonal=None, range=rng)
            for r in result.series.to_dicts()]  # fmt: skip
    svc.profiles.cached = lambda source, e: SimpleNamespace(  # type: ignore[method-assign]
        series=prof, extremes=True, stale=False, window_ms=86_400_000
    )
    data = svc.panel_data(pid, width_px=800)
    normal = data["overlays"]["normal"]
    assert set(normal["series"]) == set(keep) and normal["unmatched"] == []
    (note,) = [c for c in data["located"] if c["code"] == "others_no_normal"]
    assert "'others' band" in note["message"] and note["severity"] == "info"


async def test_rescope_says_the_kept_lines_are_ranked_on_the_new_range(tmp_path):
    svc = make_service(tmp_path, ServicesSource())
    q = await svc.query("sum by (service_name) (rate(errors_total[1m]))",
                        start="now-2h", end="now-1h", step="1m")  # fmt: skip
    pid = svc.show(q["dataset"], "Which services error?").panel.id
    res = await svc.rescope(pid, "now-3h", "now-1h")
    assert res.panel.spec["layers"][0]["top"]
    (w,) = [i for i in res.issues if i.rule == "series_cut_reranked"]
    assert "ranked on the new time range" in w.message and f"same series as {pid}" in w.message
