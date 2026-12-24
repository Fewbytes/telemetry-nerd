"""Seasonal comparison for latency (bead lkn.7): the histogram per cycle, never percentiles."""

import asyncio
import math
import re

import numpy as np
import pytest

from telemetry_nerd.analysis.histogram import from_matrix, histogram_expr
from telemetry_nerd.analysis.seasonal_dist import (
    Hist,
    common_edges,
    compare_tail,
    default_threshold,
    snap,
)
from telemetry_nerd.charts.spec import Window
from telemetry_nerd.model.time import parse_iso_time
from tests.unit.fakes import FakeSource, make_service
from tests.unit.seasonal_dist_sim import LE, _cdf, run, scenario
from tests.unit.test_seasonal import DAY, MON, H


def test_default_and_requested_thresholds():
    now, cyc = scenario(1, 4, 50_000, 0.05)
    edges = common_edges([now, *cyc])
    assert set(edges) <= set(LE)
    x, enough = default_threshold(cyc, edges)
    assert x == 0.25 and enough  # median 80 ms, sigma 0.6: ~3% above 250 ms, 0.1% above 500 ms
    edges = np.array([0.1, 0.25, 0.5])
    assert snap(0.3, edges) == 0.25 and snap(0.25, edges) == 0.25 and snap(0.45, edges) == 0.5


def test_usual_unusual_atypical_and_insufficient_cycles():
    c = run(3, 4, 50_000, 0.0)
    assert c.verdict == "usual", c.reasons
    assert len(c.kept) == 4 and c.share.p_interval[0] < c.share.value < c.share.p_interval[1]
    slow = run(3, 4, 50_000, 0.0, tail=0.05)
    assert slow.verdict == "unusual" and slow.direction == "higher", slow.reasons
    assert slow.shape > max(slow.shape_previous)
    rng = np.random.default_rng(5)
    now, cyc = scenario(5, 5, 50_000, 0.0)
    from tests.unit.seasonal_dist_sim import window_hist

    cyc[1] = window_hist(rng, 2, 50_000, 0.0, tail=0.2)  # an incident in the reference
    c = compare_tail(now, cyc, 0.25, "1w")
    assert [(h.j, why) for h, why in c.excluded] == [(2, "atypical")]
    assert c.verdict == "usual", c.reasons
    now, cyc = scenario(2, 3, 2_000, 0.05)
    cyc[0] = Hist(1, 0, 0, np.array([]), np.array([]), np.array([]), 0.0)
    c = compare_tail(now, cyc, 0.25, "1d")
    assert c.verdict == "insufficient_history" and "2 usable" in c.reasons[0]
    assert [why for _, why in c.excluded] == ["missing"]


@pytest.mark.calibration
def test_share_band_calibration_and_false_alarms():
    cov = alarms = 0
    seeds = 60
    for s in range(seeds):
        c = run(70_000 + s, 4, 2_000, 0.05)
        cov += c.share.normal[0] <= c.share.value <= c.share.normal[1]
        alarms += c.verdict == "unusual"
    print(f"coverage {cov / seeds:.3f} (nominal 0.90), false alarms {alarms}/{seeds}")
    assert 0.8 <= cov / seeds <= 0.98
    assert alarms <= 2


# --- end to end over a fake source -----------------------------------------------------------
SAT = MON + 5 * DAY + 8 * H


class LatencySource(FakeSource):
    """A latency histogram (classic le buckets); `slow` moves a share of requests x5 slower in
    [a, b)."""

    def __init__(self, slow=None):
        super().__init__(n_series=1)
        self.slow = slow

    async def fetch_histogram(self, selector, by, rng, step_ms):
        self.calls += 1
        result = []
        ts = list(range(rng.start_ms, rng.end_ms + 1, step_ms))
        cum = []
        for t in ts:
            g = np.random.default_rng(t // step_ms)
            mc = math.log(0.08) + g.normal(0, 0.1)
            p = np.diff(np.concatenate([[0.0], _cdf(LE, mc, 0.6), [1.0]]))
            if self.slow and self.slow[0] <= t < self.slow[1]:
                ps = np.diff(np.concatenate([[0.0], _cdf(LE, mc + math.log(5), 0.6), [1.0]]))
                p = (1 - self.slow[2]) * p + self.slow[2] * ps
            cum.append(np.cumsum(g.multinomial(400, p / p.sum())))
        for i, le in enumerate([*LE, math.inf]):
            result.append({
                "metric": {"le": "+Inf" if math.isinf(le) else f"{le:g}"},
                "values": [[t / 1000, str(float(c[i]))] for t, c in zip(ts, cum, strict=True)],
            })  # fmt: skip
        return from_matrix(self.name, result, expr=histogram_expr(selector, by, step_ms))


P99 = "histogram_quantile(0.99, sum by (le) (rate(http_request_duration_seconds_bucket[5m])))"


def _p99(svc, start, hours=6):
    out = asyncio.run(svc.query(P99, start=str(start), end=str(start + hours * H), step="5m"))
    return out["dataset"]


def test_percentile_and_distribution_series_compare_the_histogram_per_cycle(tmp_path):
    svc = make_service(tmp_path, source=LatencySource())
    out = asyncio.run(svc.compare_seasonal(_p99(svc, SAT), cycles=["1d", "1w"]))
    assert out["kind"] == "distribution" and "never pooled" in out["method"]
    (s,) = out["series"]
    assert s["verdict"] == "usual", s["reasons"]
    ref = s["reference"]
    assert ref["scheme"] in ("1d", "1w") and all(c["n"] > 20_000 for c in ref["cycles"])
    assert s["threshold"]["x"] == 0.25 and "not from now" in s["threshold"]["how"]
    assert s["share_over"]["evidence"]["name"] == "seasonal_share_over"
    assert len(str(out)) < 6000
    # spec §5.4: a usual window sits inside the cycle-to-cycle (common-cause) envelope
    assert s["source"] == s["share_over"]["evidence"]["source"] == "common_cause"
    assert "special_cause" not in {v["source"] for v in s["variation"]}
    # a distribution dataset is compared too
    d = asyncio.run(svc.query_distribution(
        "http_request_duration_seconds_bucket", start=str(SAT), end=str(SAT + 6 * H), step="5m"
    ))["dataset"]  # fmt: skip
    out = asyncio.run(svc.compare_seasonal(d, cycles=["1w"]))
    assert out["histogram"]["now"] == d and out["series"][0]["verdict"] == "usual"
    # 8qt: like the series branch, the share statistic over a dataset (or a cycle's histogram
    # dataset) of unknown uncertainty is a lower bound, flagged and caveated.
    from dataclasses import replace

    d = _p99(svc, SAT)
    clean = asyncio.run(svc.compare_seasonal(d, cycles=["1w"]))
    ev = clean["series"][0]["share_over"]["evidence"]
    assert "input_uncertainty" not in ev["params"]
    assert "input_uncertainty_unknown" not in clean["caveats"]
    meta = svc.datasets.meta
    svc.datasets.meta = lambda i: (  # the input, and every fetch after it, of unknown uncertainty
        replace(meta(i), source_caveats=["no_uncertainty"]) if i != d else meta(i)
    )
    marked = asyncio.run(svc.compare_seasonal(d, cycles=["1w"]))
    assert "input_uncertainty_unknown" in marked["caveats"]
    ev = marked["series"][0]["share_over"]["evidence"]
    assert ev["params"]["input_uncertainty"] == "unknown"
    assert any(
        v.get("caveat") == "input_uncertainty_unknown" and v["source"] == "measurement_system"
        for v in marked["series"][0]["variation"]
    )


def test_slow_tail_now_is_unusual_and_summary_quantiles_are_refused(tmp_path):
    svc = make_service(tmp_path, source=LatencySource(slow=(SAT, SAT + 6 * H + 1, 0.05)))
    out = asyncio.run(svc.compare_seasonal(_p99(svc, SAT), cycles=["1w"], threshold=0.3))
    (s,) = out["series"]
    assert s["threshold"]["x"] == 0.25 and "snapped" in s["threshold"]["how"]
    assert s["verdict"] == "unusual" and s["direction"] == "higher", s["reasons"]
    assert s["source"] == s["share_over"]["evidence"]["source"] == "special_cause"
    assert "special_cause" in {v["source"] for v in s["variation"]}
    q = asyncio.run(svc.query('rpc_latency{quantile="0.99"}', start=str(SAT), end=str(SAT + H)))
    meta = svc.datasets.meta(q["dataset"])
    assert meta.representation == "quantile"
    with pytest.raises(ValueError, match="histogram per cycle"):
        asyncio.run(svc.compare_seasonal(q["dataset"]))


def test_cycle_datasets_of_unknown_uncertainty_or_missing_mark_the_statistic(tmp_path):
    """Only a cycle dataset (never the input or the now fetch) is of unknown uncertainty."""
    from dataclasses import replace

    for which in ([-1], [1, 2]):
        svc = make_service(tmp_path, source=LatencySource())
        d = _p99(svc, SAT)
        fetched: list[str] = []
        orig = svc.seasonal_dist._qd

        async def qd(*a, _orig=orig, _fetched=fetched, **k):
            out = await _orig(*a, **k)
            _fetched.append(out["dataset"])
            return out

        svc.seasonal_dist._qd = qd
        meta = svc.datasets.meta
        svc.datasets.meta = lambda i, meta=meta, fetched=fetched, which=which: (
            # fetched[0] is the now fetch; the rest are the cycles
            replace(meta(i), source_caveats=["no_uncertainty"])
            if i in {fetched[w] for w in which if -len(fetched) <= w < len(fetched)}
            else meta(i)
        )
        out = asyncio.run(svc.compare_seasonal(d, cycles=["1w"]))
        assert len(fetched) > 3
        assert "input_uncertainty_unknown" in out["caveats"]
        ev = out["series"][0]["share_over"]["evidence"]
        assert ev["params"]["input_uncertainty"] == "unknown"
    # 8qt review: the placeholder for a series absent from a cycle has no dataset.
    from telemetry_nerd.core.seasonal_dist_ops import SeasonalDistOps
    from tests.unit.compute_loopback import loopback

    svc = loopback(make_service(tmp_path, source=LatencySource()))  # the patch is in this process
    d = _p99(svc, SAT)
    real = SeasonalDistOps._hists

    def hists(self, ds, w0, w1, j):
        return {} if j == 1 else real(self, ds, w0, w1, j)  # the series is missing from cycle 1

    SeasonalDistOps._hists = hists  # type: ignore[method-assign]
    try:
        out = asyncio.run(svc.compare_seasonal(d, cycles=["1w"]))
    finally:
        SeasonalDistOps._hists = real  # type: ignore[method-assign]
    (s,) = out["series"]
    assert [e["reason"] for e in s["reference"]["excluded"]] == ["missing"]
    assert "input_uncertainty_unknown" not in out["caveats"]  # clean inputs stay unflagged


def test_show_seasonal_refuses_a_latency_dataset_and_draw_gives_working_calls(tmp_path):
    """9lv: a latency comparison is one histogram per cycle, no curve: show(mark='seasonal')
    says so (not 'no seasonal comparison yet'), and the calls in `draw` work."""
    svc = make_service(tmp_path, source=LatencySource())
    d = _p99(svc, SAT)
    with pytest.raises(ValueError, match="no seasonal panel") as e:  # before compare_seasonal
        svc.show(d, "q?", mark="seasonal")
    assert f'compare_seasonal("{d}") first' in str(e.value)
    out = asyncio.run(svc.compare_seasonal(d, cycles=["1w"]))
    cyc = out["series"][0]["reference"]["cycles"][0]
    assert cyc["dataset"] and cyc["end"] > cyc["start"]
    with pytest.raises(ValueError, match="no seasonal panel") as e:
        svc.show(d, "q?", mark="seasonal")
    assert str(e.value) == out["draw"]
    assert "no seasonal comparison" not in out["draw"]
    calls = re.findall(r'show\("(d\d+)", question, mark="histogram", windows=\[\{"start": '
                       r'"([^"]+)", "end": "([^"]+)", "label": "([^"]+)"\}\]\)', out["draw"])  # fmt: skip
    assert [c[0] for c in calls] == [out["histogram"]["now"], cyc["dataset"]]
    for ds, a, b, label in calls:
        w = [Window(start_ms=parse_iso_time(a), end_ms=parse_iso_time(b), label=label)]
        shown = svc.show(ds, "Is this window's tail unusual?", mark="histogram", windows=w)
        assert not [i for i in shown.issues if i.severity == "error"]
    # a distribution dataset is refused the same way
    dist = asyncio.run(svc.query_distribution(
        "http_request_duration_seconds_bucket", start=str(SAT), end=str(SAT + 6 * H), step="5m"
    ))["dataset"]  # fmt: skip
    with pytest.raises(ValueError, match="no seasonal panel"):
        svc.show(dist, "q?", mark="seasonal")
