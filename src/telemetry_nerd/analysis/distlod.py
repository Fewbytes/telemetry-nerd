"""Level of detail for distributions (spec §6.5).

Counts are additive, so summing columns in time and merging adjacent value buckets is
exact. Merged buckets are unions of whole source buckets: never finer than the source
and never split.
"""

from __future__ import annotations

import polars as pl

PX_PER_COLUMN = 2
PX_PER_ROW = 4
FACET_HEIGHT_SINGLE = 260
_KEYS = ["series_id", "ts_ms", "bucket_lo", "bucket_hi"]

Mapping = list[tuple[float, float]] | None


def window_histogram(
    rows: pl.DataFrame, cols: pl.DataFrame, step_ms: int, start_ms: int, end_ms: int
) -> dict[str, dict]:
    """Sum whole columns (ts - step, ts] that overlap [start, end], per series. The window
    snaps outward to those columns; n and counts are sums (additive)."""
    inside = (pl.col("ts_ms") > start_ms) & (pl.col("ts_ms") - step_ms < end_ms)
    c = (
        cols.filter(inside)
        .group_by("series_id")
        .agg(pl.col("n").sum(), pl.len().alias("columns"),
             pl.col("ts_ms").min().alias("first"), pl.col("ts_ms").max().alias("last"))
        .sort("series_id")  # group_by order is random per process; callers take the first
    )  # fmt: skip
    r = (
        rows.filter(inside)
        .group_by("series_id", "bucket_lo", "bucket_hi")
        .agg(pl.col("count").sum())
        .sort("series_id", "bucket_hi", "bucket_lo")
    )
    out: dict[str, dict] = {}
    for row in c.iter_rows(named=True):
        b = r.filter(pl.col("series_id") == row["series_id"])
        out[row["series_id"]] = {
            "start_ms": row["first"] - step_ms,
            "end_ms": row["last"],
            "n": row["n"],
            "columns": row["columns"],
            "lo": b["bucket_lo"].to_list(),
            "hi": b["bucket_hi"].to_list(),
            "c": b["count"].to_list(),
        }
    return out
