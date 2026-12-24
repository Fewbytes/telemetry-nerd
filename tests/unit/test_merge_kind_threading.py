"""Time merging follows the dataset's merge kind at every call site (09qv.2, principle 10):
analyze, spectrum, fleet, filter and the panel payloads; an unmergeable kind is never averaged
(principle 19: not applicable, naming mergeable_over_time)."""

import inspect
from types import SimpleNamespace

import numpy as np
import polars as pl
import pytest

from telemetry_nerd.analysis import resample
from telemetry_nerd.analysis.resample import (
    NotApplicable,
    lod,
    merge_ratio_parts,
    mergeable_over_time,
    rebucket,
    require_mergeable,
)
from telemetry_nerd.core.panel_payloads import limit_payload
from telemetry_nerd.devtools.synthetic import periodic_buckets
from telemetry_nerd.model.series import BUCKET_SCHEMA
from telemetry_nerd.model.time import TimeRange
from tests.unit.compute_loopback import loopback
from tests.unit.fakes import make_service
from tests.unit.test_fleet_service import fleet
from tests.unit.test_fleet_service import put as put_fleet

M, DAY, STEP = 60_000, 86_400_000, 15_000
SHAPE = ("condition", "required", "observed", "met")


def table(rows):
    cols = {name: [r[i] for r in rows] for i, name in enumerate(BUCKET_SCHEMA.names())}
    return pl.DataFrame(cols, schema=BUCKET_SCHEMA)


# the audit's example: values 1, 10, 1, 1 with sample counts 1, 100, 1, 1 in one minute
AUDIT = [(STEP * (i + 1), "s", v, v, v, c) for i, (v, c) in enumerate(((1.0, 1), (10.0, 100), (1.0, 1), (1.0, 1)))]  # fmt: skip


@pytest.mark.parametrize(
    ("kind", "merged"),
    [
        ("sample_mean", 1003 / 103),  # count-weighted
        ("time_mean", 13 / 4),  # equal weight per query bucket, not 9.74
        ("sum", 13 / 4),  # per-tile mean (the total is 13)
        ("max", 10.0),
        ("min", 1.0),
    ],
)
def test_lod_merges_by_the_kind_it_is_given(kind, merged):
    out, step = lod(table(AUDIT), STEP, TimeRange(STEP, 4 * STEP), 1, kind)
    assert step == 4 * STEP
    assert out["avg"].to_list() == [pytest.approx(merged)]
    assert out["min"].to_list() == [1.0] and out["max"].to_list() == [10.0]


def test_rebucket_and_lod_require_the_kind():
    for fn in (rebucket, lod):
        assert inspect.signature(fn).parameters["kind"].default is inspect.Parameter.empty
    with pytest.raises(TypeError):
        lod(table(AUDIT), STEP, TimeRange(STEP, 4 * STEP), 1)  # type: ignore[call-arg]


@pytest.mark.parametrize("kind", ["ratio", "quantile", "unknown"])
def test_unmergeable_kinds_are_not_applicable_with_the_condition(kind):
    cond = mergeable_over_time(kind)
    assert tuple(cond) == SHAPE and cond["condition"] == "mergeable_over_time"
    assert cond["met"] is False and kind in cond["observed"]
    with pytest.raises(NotApplicable, match="shorter time range") as e:
        require_mergeable("spectrum", kind, M, TimeRange(0, 4 * DAY), 4096)
    assert e.value.condition == cond
    assert "mergeable_over_time failed" in str(e.value) and ">= 2m" in str(e.value)


def test_mergeable_kinds_state_their_rule():
    assert mergeable_over_time("time_mean")["observed"].startswith("time_mean: merged as the time")
    assert mergeable_over_time("max")["met"]
    # a sample mean without counts merges as a time mean: said, not silent
    assert "unknown counts" in mergeable_over_time("sample_mean", counts_known=False)["observed"]


def test_ratio_parts_merge_as_the_ratio_of_sums():
    # 1/1 and 1/99: the mean of the ratios is 0.505, the ratio of the sums 2/100
    ts, num, den = merge_ratio_parts(np.array([STEP, 2 * STEP]), np.array([1.0, 1.0]), np.array([1.0, 99.0]), 2 * STEP)  # fmt: skip
    assert ts.tolist() == [2 * STEP] and (num / den).tolist() == [pytest.approx(0.02)]


# call sites ------------------------------------------------------------------------------------
@pytest.fixture
def kinds(monkeypatch):
    """Every kind rebucket is called with."""
    seen: list[str] = []
    real = resample.rebucket

    def spy(buckets, new_step_ms, kind):
        seen.append(kind)
        return real(buckets, new_step_ms, kind)

    monkeypatch.setattr(resample, "rebucket", spy)
    return seen


def put(svc, expr, step=M, days=4):
    r = periodic_buckets(0, days * DAY, step, [(5 * M, 3, None), (DAY, 5, None)], noise=1, seed=1)
    return svc.datasets.put(
        source="default", expr=expr, rng=TimeRange(0, days * DAY), step_ms=step,
        resolution_ms=15_000, result=r, representation="bucket_agg",
    ).id  # fmt: skip


def test_spectrum_merges_by_the_dataset_kind(tmp_path, kinds):
    svc = loopback(make_service(tmp_path))  # the spy is in this process
    out = svc.spectrum(put(svc, "max_over_time(queue_depth[1m])"))  # 5761 > 4096 points
    assert kinds == ["max"] and "coarsened" in out["caveats"]
    assert out["conditions"][0]["condition"] == "mergeable_over_time"
    assert out["conditions"][0]["met"] and "max" in out["conditions"][0]["observed"]


@pytest.mark.parametrize(
    "expr",
    [
        "sum(rate(errors_total[5m])) / sum(rate(requests_total[5m]))",
        "stddev_over_time(queue_depth[5m])",
    ],
)
def test_spectrum_and_analyze_refuse_to_average_a_ratio_or_unknown_kind(tmp_path, kinds, expr):
    svc = make_service(tmp_path)
    d = put(svc, expr)
    for call in (svc.spectrum, svc.analyze):
        with pytest.raises(NotApplicable, match="mergeable_over_time") as e:
            call(d)
        assert e.value.condition["met"] is False and "shorter time range" in str(e.value)
    assert kinds == []


def test_analyze_merges_by_the_dataset_kind(tmp_path, kinds):
    svc = loopback(make_service(tmp_path))  # the spy is in this process
    out = svc.analyze(put(svc, "rate(queue_depth_total[5m])"))
    assert set(kinds) == {"time_mean"} and "coarsened" in out["caveats"]
    assert [c["condition"] for c in out["conditions"]] == ["mergeable_over_time"]


def test_fleet_merges_by_the_dataset_kind_and_refuses_a_ratio(tmp_path, kinds):
    svc = loopback(make_service(tmp_path))  # the spy is in this process
    y = fleet(15, m=12, t=2000)[0]
    out = svc.fleet(put_fleet(svc, y, expr="max_over_time(node_load1[1m])"))
    assert kinds == ["max"] and out["conditions"][0]["met"]
    with pytest.raises(NotApplicable, match="fleet not applicable"):
        svc.fleet(
            put_fleet(svc, y, expr="sum(rate(errors_total[5m])) / sum(rate(requests_total[5m]))")
        )


@pytest.mark.parametrize("expr", ["sum(rate(errors_total[5m])) / sum(rate(requests_total[5m]))", "max_over_time(queue_depth[5m])", "stddev_over_time(queue_depth[5m])"])  # fmt: skip
def test_filter_refuses_kinds_a_weighted_mean_changes(tmp_path, expr):
    svc = make_service(tmp_path)
    with pytest.raises(NotApplicable, match="filter not applicable.*hint") as e:
        svc.filter(put(svc, expr), "lowpass", "1h", "trend")
    assert e.value.condition["condition"] == "mergeable_over_time"


def test_filter_panel_merges_raw_and_removed_by_the_kind(tmp_path, kinds):
    svc = make_service(tmp_path)
    d = put(svc, "rate(queue_depth_total[5m])")
    out = svc.filter(d, "highpass", "2h", "bursts")
    assert out["summary"]["conditions"][0]["met"]
    p = svc.show(out["dataset"], "Bursts?").panel
    kinds.clear()
    data = svc.panel_data(p.id, 800)
    assert data["raw"] and data["removed"]
    assert kinds and set(kinds) == {"time_mean"}  # main line, raw, removed


def test_limit_lines_merge_by_their_own_kind(tmp_path, kinds):
    svc = make_service(tmp_path)
    panel = svc.datasets.meta(put(svc, "queue_depth"))
    line = put(svc, "max_over_time(queue_limit[1m])")
    ln = SimpleNamespace(
        kind="limit", metric="queue_limit", label=None, hi=True, tone="limit", value=None,
        origin="pack", confidence=None, basis="b", dataset=line,
    )  # fmt: skip
    out = limit_payload(svc.datasets, SimpleNamespace(lines=[ln], notes=[]), panel, {}, 800)
    assert out["lines"][0]["series"] and kinds == ["max"]


def test_a_coarsened_born_ratio_is_the_ratio_of_its_merged_parts(tmp_path):
    """A ratio over a born counter, coarsened: numerator and denominator are merged first (the
    numerator read as 0 where the denominator reports), then divided: never the mean of ratios."""
    from tests.unit.test_born_counters import _table
    from tests.unit.test_born_ratio_round5 import D3, DEN, NUM

    svc = make_service(tmp_path)
    ts = np.arange(1, 41) * M
    den = np.tile([1.0, 99.0], 20)
    lab = {"service_name": "payment"}
    born = ts > 10 * M  # the error series exists from step 11
    ids = []
    for expr, rows in [
        (NUM, [(lab, ts[born], np.ones(born.sum()))]),
        (DEN, [(lab, ts, den)]),
        (D3, [(lab, ts[born], 1.0 / den[born])]),
    ]:
        ids.append(svc.datasets.put(
            source="default", expr=expr, rng=TimeRange(M, 40 * M), step_ms=M,
            resolution_ms=15_000, result=_table(rows), representation="bucket_agg",
        ).id)  # fmt: skip
    prep = svc.signal._prepare(ids[2], "analyze", 20, ratio=(ids[0], ids[1]), min_points=4)
    assert prep.step_ms == 2 * M and "coarsened" in prep.caveats
    (cond,) = prep.conditions
    assert cond["met"] and "ratio of their sums" in cond["observed"]
    (_, cts, y) = next(iter(prep.series.values()))
    assert cts.tolist() == (np.arange(1, 21) * 2 * M).tolist()
    # 0 events read before the birth; after it 2 errors over 100 calls, not mean(1, 1/99)
    assert y[:5].tolist() == [0.0] * 5 and y[5:] == pytest.approx(0.02)
