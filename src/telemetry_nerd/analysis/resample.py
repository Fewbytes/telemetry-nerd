# src/telemetry_nerd/analysis/resample.py
"""Re-aggregation that never erodes peaks or biases means."""

from __future__ import annotations

import math

import numpy as np
import polars as pl
import pyarrow as pa

from telemetry_nerd.analysis.mergekind import UNMERGEABLE, MergeKind
from telemetry_nerd.model.series import BUCKET_SCHEMA
from telemetry_nerd.model.time import TimeRange, format_duration


def rebucket(buckets: pa.Table, new_step_ms: int, kind: MergeKind) -> pa.Table:
    """Merge buckets into coarser ones ending at multiples of new_step_ms, by the rule of `kind`
    (required: the dataset's `merge_kind`, principle 10): sample mean (count-weighted; the plain
    mean, i.e. a time mean, where any count is unknown), time mean (`time_mean`, `sum`: equal
    weight, every query bucket spans the same time), or the extreme of the envelope (`max`, `min`). The envelope is kept
    for every kind. Raises for kinds that cannot be merged (ratio, quantile, unknown)."""
    if kind in UNMERGEABLE:
        raise ValueError(f"{kind} buckets cannot be merged: keep the dataset's own step")
    if buckets.num_rows == 0:
        return buckets
    raw = pl.from_arrow(buckets)
    # NaN (non-finite, a positive observation) never poisons a merged value; a merged bucket
    # with no finite value stays NaN where any member was NaN, null (no value) otherwise
    df = raw.with_columns(pl.col("avg", "min", "max").fill_nan(None))
    nan_cell = pl.any_horizontal(pl.col("avg", "min", "max").is_nan()).alias("_nan")
    df = df.with_columns(raw.select(nan_cell))
    k = new_step_ms
    nan_in = pl.col("_nan").any()
    nan = pl.lit(math.nan)
    total = pl.col("count").sum()
    has_value = pl.col("avg").is_not_null().any()
    weight = pl.col("count").filter(pl.col("avg").is_not_null()).sum()  # null avg carries no mean
    # a null count is unknown (code outputs), never zero: where any is unknown the merged bucket
    # is the plain mean of its values and its count stays unknown
    known = pl.col("count").is_not_null().all()
    by_count = pl.when(~known).then(pl.col("avg").mean()).when(weight > 0)
    by_count = by_count.then((pl.col("avg") * pl.col("count")).sum() / weight)
    merged_avg = {
        "sample_mean": by_count,
        "time_mean": pl.when(has_value).then(pl.col("avg").mean()),
        "sum": pl.when(has_value).then(pl.col("avg").mean()),
        "max": pl.when(has_value).then(pl.col("max").max()),
        "min": pl.when(has_value).then(pl.col("min").min()),
    }[kind]
    out = (
        df.with_columns(((pl.col("ts_ms") + k - 1) // k * k).alias("ts_ms"))
        .group_by(["series_id", "ts_ms"])
        .agg(
            merged_avg.when(nan_in).then(nan).otherwise(None).alias("avg"),
            *(  # a bucket with a value but no min/max (not given by code): the envelope is unknown
                pl.when((pl.col(c).is_null() & pl.col("avg").is_not_null()).any())
                .then(None)
                .when(pl.col(c).is_null().all() & nan_in)
                .then(nan)
                .otherwise(getattr(pl.col(c), c)())
                .alias(c)
                for c in ("min", "max")
            ),
            pl.when(known).then(total).otherwise(None).alias("count"),
        )
        .sort(["series_id", "ts_ms"])
        .select(BUCKET_SCHEMA.names)
    )
    return out.to_arrow().cast(BUCKET_SCHEMA)


def coarse_step(step_ms: int, rng: TimeRange, width_px: int) -> int:
    """The query step times the smallest factor that fits the time range in `width_px` buckets."""
    n_buckets = (rng.end_ms - rng.start_ms) // step_ms + 1
    return step_ms * max(1, math.ceil(n_buckets / max(1, width_px)))


def lod(
    buckets: pa.Table, step_ms: int, rng: TimeRange, width_px: int, kind: MergeKind
) -> tuple[pa.Table, int]:
    """Reduce to roughly one bucket per pixel by the rule of `kind` (required: the dataset's
    `merge_kind`), preserving min/max envelopes. Buckets of a kind that cannot be merged are
    returned at their own step: a caller that needs the coarser step checks
    `require_mergeable` first."""
    new_step = coarse_step(step_ms, rng, width_px)
    if kind in UNMERGEABLE or new_step == step_ms:
        return buckets, step_ms
    return rebucket(buckets, new_step, kind), new_step


#: principle 19's applicability condition for merging query buckets over time (09qv.2)
MERGEABLE_OVER_TIME = "mergeable_over_time"

_RULE: dict[str, str] = {
    "sample_mean": "the count-weighted mean of the bucket averages",
    "time_mean": "the time-weighted mean (equal weight per query bucket)",
    "sum": "the per-tile mean (their total is the sum)",
    "max": "the maximum",
    "min": "the minimum",
}
_WHY: dict[str, str] = {
    "ratio": "a ratio merges as the ratio of its parts' sums, never the mean of ratios",
    "quantile": "percentiles are never merged",
    "unknown": "no merge rule is known for this expression",
}


class NotApplicable(ValueError):
    """A model refused because an applicability condition failed (principle 19); `condition`
    is the failed one as {condition, required, observed, met}."""

    def __init__(self, message: str, condition: dict) -> None:
        super().__init__(message)
        self.condition = condition


def mergeable_over_time(kind: MergeKind, counts_known: bool = True) -> dict:
    """The condition for merging query buckets of `kind` over time, checked: the kind has a
    merge rule (principle 10). A sample mean with unknown counts merges as a time mean, and the
    observed text says so."""
    met = kind not in UNMERGEABLE
    if not met:
        observed = f"{kind}: {_WHY[kind]}"
    elif kind == "sample_mean" and not counts_known:
        observed = "sample_mean with unknown counts: merged as a time mean (equal weight)"
    else:
        observed = f"{kind}: merged as {_RULE[kind]}"
    return {
        "condition": MERGEABLE_OVER_TIME,
        "required": "a merge kind with a rule over time (sample_mean, time_mean, sum, max, min)",
        "observed": observed,
        "met": met,
    }


def require_mergeable(
    op: str, kind: MergeKind, step_ms: int, rng: TimeRange, cap: int, counts_known: bool = True
) -> dict:
    """The `mergeable_over_time` condition of an op that coarsens a time range of more than
    `cap` query steps; raises NotApplicable (with a shorter range or coarser query step hint)
    when `kind` cannot be merged, never averaging it."""
    cond = mergeable_over_time(kind, counts_known)
    if not cond["met"]:
        raise not_mergeable(op, cond, step_ms, rng, cap)
    return cond


def not_mergeable(op: str, cond: dict, step_ms: int, rng: TimeRange, cap: int) -> NotApplicable:
    """The refusal of an op whose time range needs coarsening and whose `cond`
    (mergeable_over_time) failed."""
    n = (rng.end_ms - rng.start_ms) // step_ms + 1
    coarse = format_duration(coarse_step(step_ms, rng, cap))
    return NotApplicable(
        f"{op} not applicable: condition {cond['condition']} failed (required: "
        f"{cond['required']}; observed: {cond['observed']}). {n} query steps exceed {op}'s "
        f"{cap} and the query buckets cannot be merged locally (hint: a shorter time range of "
        f"<= {cap} query steps, or re-query at a query step >= {coarse} so the source "
        "evaluates the expression per bucket)",
        cond,
    )


def merge_ratio_parts(
    ts: np.ndarray, num: np.ndarray, den: np.ndarray, new_step_ms: int
) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    """A ratio's numerator and denominator (per query bucket, both time-merged kinds: rates or
    tiles) merged into coarser buckets ending at multiples of new_step_ms: each part's mean over
    the query buckets where the ratio is defined, so numerator / denominator is the ratio of
    sums (principle 10), never the mean of the ratios. Returns (ts, numerator, denominator)."""
    ts = np.asarray(ts, np.int64)
    k = new_step_ms
    end = (ts + k - 1) // k * k
    out_ts, inv, n = np.unique(end, return_inverse=True, return_counts=True)
    merged = [np.bincount(inv, weights=np.asarray(v, float)) / n for v in (num, den)]
    return out_ts, merged[0], merged[1]
