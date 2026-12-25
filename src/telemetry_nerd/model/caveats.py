"""Structured caveats that know where they apply (spec 2026-10-02 §4)."""

from __future__ import annotations

from bisect import bisect_left
from collections.abc import Sequence
from typing import Literal

from pydantic import BaseModel

from telemetry_nerd.model.bucket_state import FailedSpan
from telemetry_nerd.model.time import format_duration

Severity = Literal["info", "warn", "blocks_claim"]


class Where(BaseModel):
    spans: list[tuple[int, int]] | None = None  # real time [start, end] in ms
    series: list[str] | None = None  # series ids; None = all series


class Caveat(BaseModel):
    code: str
    severity: Severity = "warn"
    message: str
    where: Where | None = None  # None = whole panel
    source: str


def runs(ts: Sequence[int], step_ms: int) -> list[tuple[int, int]]:
    """Contiguous bucket ends -> time spans; a bucket ending at t covers (t - step, t]."""
    out: list[tuple[int, int]] = []
    for t in sorted(ts):
        if out and t - out[-1][1] == step_ms:
            out[-1] = (out[-1][0], t)
        else:
            out.append((t - step_ms, t))
    return out


NO_REASON = "source could not tell"
MAX_WHERE_SERIES = 50  # located caveats name at most this many series


def failure_reasons(failed: Sequence[FailedSpan], ts: Sequence[int], step_ms: int) -> list[str]:
    """Reasons of the failed fetches that touch these buckets (ends `ts`, each covering
    (t - step, t]): a bucket is in a failed span [a, b] when a <= t < b + step. Failed spans are
    grid-aligned (a, b are bucket ends of the dataset's step), so at that step this is exactly
    compute's a <= t <= b; for coarser buckets it is deliberately wider (a failed fine bucket
    anywhere inside the coarse one counts), and an off-grid span reaches the bucket it overlaps. Sorted, unique;
    empty when no failure reaches them (a caveat never cites a failure elsewhere in the window)."""
    ordered = sorted(ts)
    out: set[str] = set()
    for a, b, reason in failed:
        i = bisect_left(ordered, a)
        if i < len(ordered) and ordered[i] < b + step_ms:
            out.add(reason)
    return sorted(out)


SUBQUERY_FILLS_GAPS = "subquery_fills_gaps"
CADENCE_OR_LOSS = "cadence_or_loss"
CADENCE_REASON = (
    "0-sample buckets at a regular spacing: a series interval a little slower than the query "
    "step, or a scrape lost at that spacing; counts cannot tell"
)
LEFT_AND_REJOINED = "left_and_rejoined"


def _total(spans: list[tuple[int, int]]) -> str:
    return format_duration(sum(b - a for a, b in spans))
