"""Calendar cadences (month, quarter, year): steps no fixed millisecond count holds, since months
are 28-31 days long."""

from __future__ import annotations

import math
from collections.abc import Sequence
from dataclasses import dataclass
from datetime import UTC, datetime
from functools import reduce


@dataclass(frozen=True)
class CalendarStep:
    """A calendar cadence (1mo, 1q, 1y): months are 28-31 days, so no fixed ms step holds it."""

    months: int
    label: str


_CALENDAR_LABELS = {1: "1mo", 3: "1q", 12: "1y"}


def calendar_step_of_label(label: str) -> CalendarStep:
    """The cadence named `label` (1mo, 1q, 1y); ValueError for any other."""
    for months, known in _CALENDAR_LABELS.items():
        if known == label:
            return CalendarStep(months, label)
    raise ValueError(
        f"no calendar cadence {label!r}; expected one of {sorted(_CALENDAR_LABELS.values())}"
    )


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
