"""Inline series handed over by the caller (Claude) to be drawn, with no source behind them.

Parsed once at the boundary into a `FetchResult` on a shared time grid; `TelemetryService.plot_inline`
stores it as fixed data (a code output of the pseudo node `INLINE_NODE`), so no path re-fetches
it or looks its expression up in a catalog."""

from __future__ import annotations

import math
from collections.abc import Sequence
from dataclasses import dataclass
from datetime import UTC, datetime
from functools import reduce
from itertools import pairwise

import pyarrow as pa

from telemetry_nerd.core.plot_table import PlotReason, PlotTableError
from telemetry_nerd.model.series import (
    BUCKET_SCHEMA,
    SERIES_SCHEMA,
    FetchResult,
    labels_json,
    series_id,
)
from telemetry_nerd.model.time import parse_time

INLINE_NODE = "inline"
INLINE_OUTPUT = "plot"
INLINE_SOURCE = "inline"
INLINE_EXPR = f"code:{INLINE_NODE}/{INLINE_OUTPUT}"
SAMPLE_OUTPUT = "sample"
SAMPLE_EXPR = f"code:{INLINE_NODE}/{SAMPLE_OUTPUT}"
MIN_STEP_MS = 1_000
MAX_GRID_BUCKETS = 20_000  # a grid finer than this makes the bucket-state pass needlessly slow


@dataclass(frozen=True)
class InlineSeries:
    label: str
    ts_ms: tuple[int, ...]
    values: tuple[float, ...]


@dataclass(frozen=True)
class InlineData:
    result: FetchResult
    start_ms: int
    end_ms: int
    step_ms: int  # the largest step every timestamp is a whole number of steps after start_ms


def parse_inline_series(raw: list[dict], now_ms: int) -> list[InlineSeries]:
    """Validate `[{label, ts: [...], values: [...]}]`; `ts` entries are epoch ms or ISO-8601
    with timezone. Raises ValueError naming the offending series."""
    if not raw:
        raise ValueError("series must hold at least one series")
    out: list[InlineSeries] = []
    for i, s in enumerate(raw):
        label = str(s.get("label", "")).strip()
        if not label:
            raise ValueError(f"series[{i}] needs a label")
        if any(o.label == label for o in out):
            raise ValueError(f"series label {label!r} is used twice")
        ts, values = s.get("ts") or [], s.get("values") or []
        if not ts or len(ts) != len(values):
            raise ValueError(
                f"series {label!r}: ts and values must be non-empty and the same length "
                f"(got {len(ts)} and {len(values)})"
            )
        stamps = tuple(parse_time(str(t), now_ms) for t in ts)
        for at, (a, b) in enumerate(pairwise(stamps), start=1):
            if b <= a:
                raise PlotTableError(
                    PlotReason.TS_NOT_INCREASING,
                    f"series {label!r}: ts must be strictly increasing, index {at} does not "
                    f"increase",
                )
        for at, v in enumerate(values):
            if not (isinstance(v, int | float) and math.isfinite(v)):
                raise PlotTableError(
                    PlotReason.NOT_FINITE,
                    f"series {label!r}: values must be finite numbers, index {at} is {v!r}",
                )
        floats = tuple(float(v) for v in values)
        out.append(InlineSeries(label, stamps, floats))
    return out


@dataclass(frozen=True)
class CalendarStep:
    """A calendar cadence (1mo, 1q, 1y): months are 28-31 days, so no fixed ms step holds it."""

    months: int
    label: str


_CALENDAR_LABELS = {1: "1mo", 3: "1q", 12: "1y"}


def calendar_step(all_ts: Sequence[int]) -> CalendarStep | None:
    """The calendar cadence the timestamps follow, or None. They follow one when every stamp has
    the same day of month (at most the 28th, which every month has) and time of day in UTC, and
    the months between them share a step of 1, 3 or 12."""
    moments = [datetime.fromtimestamp(t / 1000, UTC) for t in sorted(set(all_ts))]
    if len(moments) < 2 or moments[0].day > 28:
        return None
    if any((m.day, m.time()) != (moments[0].day, moments[0].time()) for m in moments):
        return None
    months = reduce(math.gcd, (_month_index(m) - _month_index(moments[0]) for m in moments))
    label = _CALENDAR_LABELS.get(months)
    return CalendarStep(months, label) if label else None


def calendar_slots(start_ms: int, end_ms: int, step: CalendarStep) -> list[int]:
    """Every calendar step from `start_ms` to `end_ms`, both included, as epoch ms."""
    first = datetime.fromtimestamp(start_ms / 1000, UTC)
    last = _month_index(datetime.fromtimestamp(end_ms / 1000, UTC))
    out = []
    for k in range(0, last - _month_index(first) + 1, step.months):
        month = _month_index(first) - 1 + k
        out.append(int(first.replace(year=month // 12, month=month % 12 + 1).timestamp() * 1000))
    return out


def _month_index(moment: datetime) -> int:
    return moment.year * 12 + moment.month


def inline_grid(all_ts: Sequence[int]) -> tuple[int, int, int]:
    """(start, end, step) in ms of the coarsest grid holding every timestamp, anchored at the first
    timestamp rather than the epoch: an epoch anchor shrinks the step below the data's own
    interval, and every bucket without a sample breaks the drawn line. Refuses a grid that is too
    fine or too long to draw."""
    start, end = min(all_ts), max(all_ts)
    # One timestamp has no interval to measure.
    step = reduce(math.gcd, (t - start for t in all_ts)) or MIN_STEP_MS
    if step < MIN_STEP_MS:
        raise ValueError(
            f"timestamps share no grid coarser than {MIN_STEP_MS} ms (their common step is "
            f"{step} ms): round them to whole seconds"
        )
    if (end - start) // step + 1 > MAX_GRID_BUCKETS:
        raise ValueError(
            f"timestamps span {(end - start) // step + 1} steps of {step} ms, over the "
            f"{MAX_GRID_BUCKETS} limit: pass fewer or more regular points"
        )
    return start, end, step


def inline_data(series: list[InlineSeries]) -> InlineData:
    """The series as buckets (one sample per bucket: avg = min = max) on their `inline_grid`."""
    start, end, step = inline_grid([t for s in series for t in s.ts_ms])
    ids = {s.label: series_id(INLINE_SOURCE, {"series": s.label}) for s in series}
    rows = [(t, ids[s.label], v) for s in series for t, v in zip(s.ts_ms, s.values, strict=True)]
    buckets = pa.table(
        {
            "ts_ms": [r[0] for r in rows],
            "series_id": [r[1] for r in rows],
            "avg": [r[2] for r in rows],
            "min": [r[2] for r in rows],
            "max": [r[2] for r in rows],
            "count": [1] * len(rows),
        },
        schema=BUCKET_SCHEMA,
    )
    labels = pa.table(
        {
            "series_id": list(ids.values()),
            "labels": [labels_json({"series": label}) for label in ids],
        },
        schema=SERIES_SCHEMA,
    )
    return InlineData(FetchResult(buckets, labels), start, end, step)
