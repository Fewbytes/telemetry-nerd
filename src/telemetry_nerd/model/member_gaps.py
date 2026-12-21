"""Members of an aggregated query that were silent while others reported (card cf49).

`sum(rate(x_sum))/sum(rate(x_count))` is computed at the source: a dead exporter just makes the
aggregate cover fewer members, and nothing in its own output shows it. A companion presence query
over the same range, one series per member, makes the silence visible.
"""

from __future__ import annotations

import json
import re
from dataclasses import dataclass

import polars as pl

from telemetry_nerd.analysis.exprkind import _mask_strings, _strip_comments
from telemetry_nerd.model.caveats import Caveat, Where, runs, series_name
from telemetry_nerd.model.series import FetchResult
from telemetry_nerd.model.time import format_duration, iso

CODE = "member_silent"

# the first selector that carries a range: `x_sum{service="payment"}[5m]` in rate(...) and friends
_RANGE_SELECTOR = re.compile(r"([a-zA-Z_:][a-zA-Z0-9_:]*\s*(?:\{[^{}]*\})?)\s*\[")


@dataclass(frozen=True)
class MemberGap:
    member: str  # series_name of the member's labels
    start_ms: int
    end_ms: int
    reporting: int  # members that did report in the gap's quietest bucket
    total: int  # members seen anywhere in the range

    def to_row(self) -> list:
        return [self.member, self.start_ms, self.end_ms, self.reporting, self.total]


def presence_expr(expr: str) -> str | None:
    """The query returning one series per member of `expr`'s first range selector, None when it
    has none (an aggregate over a bare instant selector is not covered)."""
    text = _mask_strings(_strip_comments(expr))
    m = _RANGE_SELECTOR.search(text)
    if m is None:
        return None
    start, end = m.span(1)
    # `le` and the metric name are not member identity: histogram buckets of one pod are one member
    return f"count without (__name__, le) ({expr[start:end].strip()})"


def member_gaps(presence: FetchResult, step_ms: int) -> list[MemberGap]:
    """Spans where a member returned no point although another did, in time order per member.
    A member's life starts at its first point: a pod that appears mid-range is not silent before."""
    if presence.buckets.num_rows == 0:
        return []
    df = pl.from_arrow(presence.buckets).select("series_id", "ts_ms")
    seen_at = {sid: set(g["ts_ms"]) for (sid,), g in df.group_by("series_id")}
    names = {
        sid: series_name(json.loads(labels))
        for sid, labels in zip(
            presence.series["series_id"].to_pylist(), presence.series["labels"].to_pylist()
        )
        if sid in seen_at
    }
    all_ts = sorted(df["ts_ms"].unique().to_list())
    reporting_at = dict(df.group_by("ts_ms").len().iter_rows())
    out: list[MemberGap] = []
    for sid in sorted(names, key=names.__getitem__):
        born = min(seen_at[sid])
        missing = [t for t in all_ts if t > born and t not in seen_at[sid]]
        for a, b in runs(missing, step_ms):
            inside = [reporting_at[t] for t in missing if a < t <= b]
            out.append(MemberGap(names[sid], a, b, min(inside), len(names)))
    return out


def gap_caveat(gap: MemberGap) -> Caveat:
    span = f"{iso(gap.start_ms)[11:16]}-{iso(gap.end_ms)[11:16]}"
    return Caveat(
        code=CODE,
        message=(
            f"{gap.member}: silent {span} ({format_duration(gap.end_ms - gap.start_ms)}) while "
            f"others reported; the aggregate covers {gap.reporting}/{gap.total} members there."
        ),
        where=Where(spans=[(gap.start_ms, gap.end_ms)]),
        source="member_presence",
    )
