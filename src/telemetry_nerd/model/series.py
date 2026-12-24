"""Series identity and the bucket representation shared by every layer."""

from __future__ import annotations

import hashlib
import json
from dataclasses import dataclass

import polars as pl

BUCKET_SCHEMA = pl.Schema(
    {
        "ts_ms": pl.Int64,
        "series_id": pl.String,
        "avg": pl.Float64,
        "min": pl.Float64,
        "max": pl.Float64,
        "count": pl.Int64,
    }
)

SERIES_SCHEMA = pl.Schema({"series_id": pl.String, "labels": pl.String})


def conform(df: pl.DataFrame, schema: pl.Schema) -> pl.DataFrame:
    """`df` with exactly `schema`'s columns, in its order, cast to its types."""
    return df.select(pl.col(n).cast(t) for n, t in schema.items())


def labels_json(labels: dict[str, str]) -> str:
    return json.dumps(dict(sorted(labels.items())), separators=(",", ":"))


def series_id(source: str, labels: dict[str, str]) -> str:
    canonical = json.dumps(
        {"source": source, "labels": dict(sorted(labels.items()))}, separators=(",", ":")
    )
    return hashlib.sha256(canonical.encode()).hexdigest()[:16]


@dataclass(frozen=True)
class FetchResult:
    buckets: pl.DataFrame  # BUCKET_SCHEMA
    series: pl.DataFrame  # SERIES_SCHEMA
    partial: int = 0  # incomplete source cells dropped (a bucket the source only half-returned)
    # chunks that failed: inclusive bucket-ts span and "ErrorClass: message" (bucket_state UNKNOWN)
    failed: tuple[tuple[int, int, str], ...] = ()
    # informational source warnings (not missing data): shown as `source_warning` caveats
    notes: tuple[str, ...] = ()
    # ids of series whose end a staleness marker proves (they stopped before their last sample
    # plus the lookback): the end is not trustworthy as "gone" (SUSPECT, 1h9.14).
    # None = the source cannot tell, which is not the same as none.
    stale_ended: tuple[str, ...] | None = None
    # (series id, bucket ts_ms) of buckets whose window held a counter reset (`resets(x[step])`
    # above 0): bucket_state flags them RESET. None = the source cannot see resets at this step.
    reset_cells: tuple[tuple[str, int], ...] | None = None


def empty_result() -> FetchResult:
    return FetchResult(BUCKET_SCHEMA.to_frame(), SERIES_SCHEMA.to_frame())
