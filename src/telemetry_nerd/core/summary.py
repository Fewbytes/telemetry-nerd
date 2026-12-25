"""Compact dataset summaries for Claude: statistics and caveats, never raw series."""

from __future__ import annotations

import polars as pl

from telemetry_nerd.datasets.store import DatasetMeta
from telemetry_nerd.model.bucket_state import STATE_SCHEMA, Flag, State, grid
from telemetry_nerd.model.caveats import (
    CADENCE_OR_LOSS,
    NO_REASON,
    SUBQUERY_FILLS_GAPS,
    failure_reasons,
    runs,
)
from telemetry_nerd.model.companions import derive_states, supplied_states
from telemetry_nerd.model.series import FetchResult
from telemetry_nerd.model.time import format_duration, iso

#: what to do instead of reading an empty result as "it does not exist" (bead rbz)
ABSENCE_ADVICE = (
    "Absence of evidence is not evidence of absence: this metric, its label names or values may "
    "not be how this source reports the entity. Before saying a service or signal does not "
    "exist, run `entities` (which services report which metric families) and catalog_search, "
    "and cite them."
)


def absence_note(source: str, expr: str, rng: object) -> str:
    """What an empty result does and does not show (bead rbz): never a basis for "X does not
    exist" on its own."""
    span = f" over {rng[0]}..{rng[1]}" if isinstance(rng, list | tuple) and len(rng) == 2 else ""
    return f"no series matched `{expr}` in source {source!r}{span}. {ABSENCE_ADVICE}"


def _round(x: float | None) -> float | None:
    return None if x is None else float(f"{x:.4g}")


UNKNOWN_SPANS_CAP = 10


def _unknown_spans(meta: DatasetMeta, df: pl.DataFrame | None) -> dict:
    """Where the data is unknown, and why: failed fetches plus UNKNOWN buckets; capped for Claude.
    Each span is [start, end, reasons]: the failures touching it, `subquery_fills_gaps` for an
    expression whose counts cannot be observed, `cadence_or_loss` for 0-sample buckets that keep a
    regular spacing (a slightly slower series interval or a periodic loss), else "source could not
    tell"."""
    ts: set[int] = set()  # straight from the dataset's failed fetches, independent of series
    for a, b, _reason in meta.failed_spans:
        ts.update(grid(max(a, meta.start_ms), min(b, meta.end_ms), meta.step_ms))
    filled: set[int] = set()
    cadence: set[int] = set()
    if df is not None and df.height:
        unknown = df.filter(pl.col("state") == int(State.UNKNOWN))
        ts.update(unknown["ts_ms"].to_list())
        flagged = lambda f: unknown.filter((pl.col("flags") & int(f)) != 0)["ts_ms"].to_list()
        filled.update(flagged(Flag.SOURCE_FILLED))
        cadence.update(flagged(Flag.CADENCE))
    spans = runs(sorted(ts), meta.step_ms)

    def why(a: int, b: int) -> str:
        inside = grid(a + 1, b, meta.step_ms)  # the bucket ends the span covers
        found = failure_reasons(meta.failed_spans, inside, meta.step_ms)
        if filled.intersection(inside):
            found = sorted({*found, SUBQUERY_FILLS_GAPS})
        if cadence.intersection(inside):
            found = sorted({*found, CADENCE_OR_LOSS})
        return "; ".join(found or [NO_REASON])

    return {
        "unknown_spans": [[iso(a), iso(b), why(a, b)] for a, b in spans[:UNKNOWN_SPANS_CAP]],
        "unknown_spans_more": max(0, len(spans) - UNKNOWN_SPANS_CAP),
    }


def _coverage(
    meta: DatasetMeta, result: FetchResult, states: pl.DataFrame | None
) -> tuple[dict[str, dict], dict, pl.DataFrame]:
    """Per series: observed/expected share, total missing, longest gap; dataset unknown spans.

    Everything comes from the bucket_state (the bundle's when given), never from re-judging
    summed counts."""
    if states is None:
        if meta.supplied and not meta.derived:
            states = supplied_states(meta, result)
        elif meta.code_node and not meta.calendar:
            states = STATE_SCHEMA.to_frame()
        else:
            states = derive_states(meta, result)
    df = states
    bad = [int(State.EMPTY), int(State.PARTIAL)]
    out: dict[str, dict] = {}
    for (sid,), g in df.group_by("series_id"):
        # UNKNOWN is neither present nor missing: out of the share and of the gaps (it is
        # reported as unknown_spans, with its reason)
        alive = g.filter(~pl.col("state").is_in([int(State.ABSENT), int(State.UNKNOWN)]))
        exp = alive["expected"].sum()
        gaps = runs(alive.filter(pl.col("state").is_in(bad))["ts_ms"].to_list(), meta.step_ms)
        longest = max((b - a for a, b in gaps), default=0)
        if ((g["flags"] & int(Flag.SOURCE_FILLED)) != 0).any():
            # coverage cannot be told from this expression: unknown, not zero
            out[sid] = {"pct": None, "missing": None, "longest_gap": None}
            continue
        unjudged = not exp and (g["state"] == int(State.UNKNOWN)).any()  # nothing could tell
        out[sid] = {
            "pct": None
            if unjudged
            else _round(min(1.0, alive["observed"].sum() / exp) if exp else 0.0),
            "missing": format_duration(sum(b - a for a, b in gaps)) if gaps else "0s",
            "longest_gap": format_duration(longest) if longest else None,
        }
    return out, _unknown_spans(meta, df), df
