import json

import numpy as np
import polars as pl
import pytest

from telemetry_nerd.analysis.stability import EXACT_STEP_METHOD, SHIFT_METHOD, SHIFT_METHOD_SHORT
from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA, FetchResult, labels_json
from telemetry_nerd.model.time import TimeRange
from telemetry_nerd.workspace.models import StatisticRef
from tests.unit.fakes import make_service
from tests.unit.test_autocorr import ar1_series

M = 60_000
N = 1440


def buckets(y, labels=None, keep=None):
    lb = labels or {"job": "x"}
    ts = np.arange(len(y), dtype=np.int64) * M
    if keep is not None:
        ts, y = ts[keep], np.asarray(y)[keep]
    sid = "s-" + "-".join(lb.values())
    n = len(ts)
    t = pl.DataFrame(
        {"ts_ms": ts, "series_id": [sid] * n, "avg": y, "min": y, "max": y, "count": [1] * n},
        schema=BUCKET_SCHEMA,
    )
    return FetchResult(t, pl.DataFrame({"series_id": [sid], "labels": [labels_json(lb)]}, schema=SERIES_SCHEMA))  # fmt: skip


def put(svc, y, expr="queue_depth", rep="bucket_agg", **kw):
    return svc.datasets.put(
        source="default", expr=expr, rng=TimeRange(0, (N - 1) * M), step_ms=M,
        resolution_ms=15_000, result=buckets(y, **kw), representation=rep,
    ).id  # fmt: skip


def step_series(seed=1):
    t = np.arange(N)
    return np.random.default_rng(seed).normal(size=N) + 10 + np.where(t >= 1000, 2.0, 0.0)


def test_analyze_step_baselines_evidence_and_sources(tmp_path):
    svc = make_service(tmp_path)
    d = put(svc, step_series())
    out = svc.analyze(d)
    assert out["baseline"] == {
        "start": "1970-01-01T00:00:00+00:00", "end": "1970-01-01T12:00:00+00:00",
        "basis": "first half of the range (default)",
    }  # fmt: skip
    (s,) = out["series"]
    assert s["verdict"] == "level_shifted" and s["n"] == N
    shift = s["stability"]["shifts"][0]
    assert (
        shift["at"].startswith("1970-01-01T16:4")
        and shift["interval"][0] < 2 < shift["interval"][1]
    )
    spc = s["spc"]
    assert spc["in_control"] is False and spc["baseline"]["n"] == 720
    assert spc["first_violations"][0]["t"] >= "1970-01-01T12:00"  # judged points only
    assert spc["detectors"]["cusum"]["p"] < 1e-6 and spc["detectors"]["cusum"]["expected"] < 2
    for e in (shift["evidence"], spc["centre"]["evidence"], spc["sigma"]["evidence"]):
        StatisticRef.model_validate(e)  # citable as-is
    assert len(json.dumps(out)) < 6000
    assert "future_range" not in out["caveats"]  # the default clock is well after the range
    # the injected shift is a special cause (spec §5.4, gkk)
    assert shift["source"] == shift["evidence"]["source"] == "special_cause"
    assert "special_cause" in _sources(s["variation"])
    assert s["spc"]["detectors"]["cusum"]["source"] == "special_cause"
    after = [v for v in s["spc"]["first_violations"] if v["t"] >= shift["at"]]
    assert after and {v["source"] for v in after} == {"special_cause"}
    # the numbers are unchanged by the labels
    assert s["verdict"] == "level_shifted" and shift["interval"][0] < 2 < shift["interval"][1]
    panel = svc.diagnostics.panel(d, None, None)
    assert {v["source"] for v in panel["series"][0]["violations"]} >= {"special_cause"}
    # a stated baseline is validated and used
    out = svc.analyze(d, "1970-01-01T02:00:00Z", "1970-01-01T08:00:00Z")
    assert out["baseline"]["basis"] == "stated" and out["series"][0]["spc"]["baseline"]["n"] == 360
    with pytest.raises(ValueError, match="inside the dataset range"):
        svc.analyze(d, "1970-01-03T00:00:00Z", "1970-01-04T00:00:00Z")
    # telemetry-nerd-k9sn: when the requested range's end is after "now", the default first-half
    # baseline (and the judged window's step count) must not be computed over a span that partly
    # doesn't exist yet. Flag it (`future_range`) and split the default baseline over the
    # observed span only, not the full requested range.
    now = 700 * M  # the dataset runs 0..(N-1)*M (~24h); only the first ~11h40m is observed
    svc = make_service(tmp_path, clock=lambda: now)  # (a second, in-memory service)
    d = put(svc, step_series())
    out = svc.analyze(d)
    assert "future_range" in out["caveats"]
    # half of the OBSERVED span (0..700*M), not half of the full requested range (0..1439*M,
    # which would end at 720*M as in the default-baseline test above)
    assert out["baseline"]["end"] == "1970-01-01T05:50:00+00:00"  # 350 * M


def test_analyze_refuses_with_hints_and_too_few_points_is_a_verdict(tmp_path):
    svc = make_service(tmp_path)
    for expr, rep, match in [
        ("histogram_quantile(0.99, sum(rate(x_bucket[5m])) by (le))", "quantile", "percentile"),
        ("http_requests_total", "bucket_agg", "raw counter"),
    ]:
        d = put(svc, step_series(), expr=expr, rep=rep)
        with pytest.raises(ValueError, match=match) as e:
            svc.analyze(d)
        assert "hint" in str(e.value) and "analyze" in str(e.value)
    svc = make_service(tmp_path)
    keep = np.zeros(N, bool)
    keep[:15] = True  # < MIN_DIAGNOSE_POINTS (16); 16..31 points go on to the gap rule
    out = svc.analyze(put(svc, step_series(), keep=keep))
    (s,) = out["series"]
    assert s["verdict"] == "insufficient_data" and "too_few_points" in s["reasons"][0]


def test_spc_panel_payload_default_and_stated_baseline(tmp_path):
    svc = make_service(tmp_path)
    d = put(svc, step_series())
    p = svc.show(d, "Did the queue depth shift?", mark="spc").panel
    assert p.spec["layers"][0]["mark"] == "spc" and p.spec["layers"][0]["windows"] == []
    data = svc.panel_data(p.id, 800)
    assert data["kind"] == "spc" and data["baseline"]["end_ms"] == 720 * M
    (s,) = data["series"]
    assert len(s["ts"]) == len(s["value"]) == len(s["centre"]) == N
    assert s["mode"] in ("individuals", "ar1_residuals") and s["sigma"] > 0
    assert s["violations"] and all(v["ts"] >= 720 * M for v in s["violations"])
    from telemetry_nerd.charts.spec import Window

    # a stated baseline window
    w = Window(start_ms=60 * M, end_ms=600 * M, label="calm")
    p = svc.show(d, "Shift vs the calm morning?", mark="spc", windows=[w]).panel
    assert p.spec["layers"][0]["windows"][0]["label"] == "baseline"
    assert svc.panel_data(p.id, 800)["baseline"]["start_ms"] == 60 * M
    with pytest.raises(ValueError, match="at most one window"):
        svc.show(d, "?", mark="spc", windows=[w, w])


async def test_mcp_analyze_tool(tmp_path):
    from telemetry_nerd.mcp.server import build_mcp
    from tests.unit.test_mcp import call, text_of

    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://127.0.0.1:7070")
    d = put(svc, step_series())
    out = json.loads(text_of(await call(mcp, "analyze", {"dataset": d})))
    assert out["series"][0]["verdict"] == "level_shifted" and "spc" in out["draw"]
    bad = await call(mcp, "analyze", {"dataset": d, "baseline_start": "1970-01-05T00:00:00Z"})
    assert bad.is_error and "hint" in text_of(bad)


# variation sources (spec §5.4, bead gkk) ------------------------------------------------------
def _sources(items):
    return {v["source"] for v in items}


def test_variation_sources_stable_gap_and_undetermined(tmp_path):
    svc = make_service(tmp_path)
    d = put(svc, np.random.default_rng(1).normal(size=N) + 10)
    out = svc.analyze(d)
    (s,) = out["series"]
    assert s["verdict"] == "stable"
    assert _sources(s["variation"]) == {"common_cause"}
    assert out["variation"] == []
    spc = s["spc"]
    assert spc["envelope"]["source"] == "common_cause"
    assert (
        spc["centre"]["evidence"]["source"] == spc["sigma"]["evidence"]["source"] == "common_cause"
    )
    # signals on a chart in control are the false alarms common cause produces
    assert {v["source"] for v in spc["first_violations"]} <= {"common_cause"}
    assert {x.get("source") for x in spc["detectors"].values()} <= {None, "common_cause"}
    svc = make_service(tmp_path)
    keep = np.ones(N, bool)
    keep[300:420] = False
    d = put(svc, np.random.default_rng(1).normal(size=N) + 10, keep=keep)
    (s,) = svc.analyze(d)["series"]
    gap = [v for v in s["variation"] if v["source"] == "measurement_system"]
    assert gap and gap[0]["missing_steps"] == 120
    svc = make_service(tmp_path)
    t = np.arange(N)
    y = np.random.default_rng(3).normal(size=N) + 10 + np.where(t >= 1000, 0.6, 0.0)
    (s,) = svc.analyze(put(svc, y))["series"]
    assert s["spc"]["in_control"] is False
    und = [v for v in s["variation"] if v["source"] == "undetermined"]
    assert und and "run rules" in und[0]["finding"]
    svc = make_service(tmp_path)
    t = np.arange(64)
    y = ar1_series(64, 0.6, 1) + 10 + np.where(t >= 32, 2.5, 0.0)
    d = svc.datasets.put(
        source="default", expr="queue_depth", rng=TimeRange(0, 63 * M), step_ms=M,
        resolution_ms=15_000, result=buckets(y), representation="bucket_agg",
    ).id  # fmt: skip
    (s,) = svc.analyze(d)["series"]
    assert s["verdict"] == "undetermined" and s["stability"]["shifts"] == []
    (u,) = s["stability"]["shifts_undetermined"]
    assert u["source"] == "undetermined" and u["at"].startswith("1970-01-01T00:32")
    assert u["p"] < 0.01 <= u["p_cautious"] and u["label_rests_on"] == "cautious"
    assert u["interval"][0] < u["delta"] < u["interval"][1] and u["n_before"] == 32
    e = StatisticRef.model_validate(u["evidence"])  # citable as-is
    assert u["evidence"]["source"] == "undetermined" and "cautious" in u["evidence"]["method"]
    assert e is not None


def test_shift_method_stated_once_per_series(tmp_path):
    # pz9o: SHIFT_METHOD sits once in stability.shift_method; every shift's evidence refers to
    # it with the short form instead of repeating ~470 characters
    svc = make_service(tmp_path)
    t = np.arange(N)
    y = np.random.default_rng(3).normal(size=N) + 10 + 3.0 * (t >= 500) - 5.0 * (t >= 900)
    y += 4.0 * (t >= 1200)
    out = svc.analyze(put(svc, y))
    (s,) = out["series"]
    st = s["stability"]
    items = st["shifts"] + st.get("shifts_undetermined", [])
    assert len(items) >= 2 and all("evidence" in x for x in items)
    assert st["shift_method"] == SHIFT_METHOD
    assert json.dumps(out).count(SHIFT_METHOD) == 1
    for x in items:
        assert x["evidence"]["method"] == SHIFT_METHOD_SHORT
        StatisticRef.model_validate(x["evidence"])  # still citable as-is


def test_an_exact_step_states_its_model_not_a_test(tmp_path):
    # eh0f: a noiseless step is a level shift between exactly constant segments; its evidence
    # names that model (no noise model), never the CUSUM test's. 09qv.8: p = 0 under the
    # typical model, the source on the held-level bound (1000 held readings, a change in 720
    # judged ones: undetermined)
    svc = make_service(tmp_path)
    y = np.where(np.arange(N) >= 1000, 5.0, 3.0)
    out = svc.analyze(put(svc, y))
    (s,) = out["series"]
    assert s["verdict"] == "undetermined" and "drifting" not in s["also"], s["reasons"]
    (x,) = s["stability"]["shifts"]
    assert x["exact"] and x["label_rests_on"] == "held_level" and x["p"] == 0
    assert 0.01 < x["p_cautious"] < 1 and x["source"] == "undetermined"
    assert x["delta"] == 2.0 and x["interval"] == [2.0, 2.0] and x["sigma_units"] is None
    assert (
        x["evidence"]["method"] == EXACT_STEP_METHOD and x["evidence"]["source"] == "undetermined"
    )
    assert any(c["condition"] == "noise_within_segments" and not c["met"] for c in s["conditions"])
    assert "shift_method" not in s["stability"]
    StatisticRef.model_validate(x["evidence"])
    json.dumps(out, allow_nan=False)
