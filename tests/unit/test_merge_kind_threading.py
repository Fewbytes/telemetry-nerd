"""Time merging follows the dataset's merge kind at every call site (09qv.2, principle 10):
analyze, spectrum, fleet, filter and the panel payloads; an unmergeable kind is never averaged
(principle 19: not applicable, naming mergeable_over_time)."""

import inspect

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
from telemetry_nerd.devtools.synthetic import periodic_buckets
from telemetry_nerd.model.series import BUCKET_SCHEMA
from telemetry_nerd.model.time import TimeRange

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
