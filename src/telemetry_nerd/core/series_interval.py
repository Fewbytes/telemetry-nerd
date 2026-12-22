"""The series interval one query is read at (bead iui2).

A source's learned resolution is its COARSEST job's series interval (bead wbw): every series then
holds a sample per step, but on a mixed source (a 5 s app job, a 30 s node job) the fine job is read
at 30 s. Per query, the series interval is the coarsest of the expression's metrics' own (the
learned interval of the jobs their series are in, checked against their sample counts; one cached
probe per metric, PromQLSource.metric_spacing), and the source's when any of them is unknown. It is
never finer than a selector's series: a window or step finer than that leaves it empty (wbw).
"""

from __future__ import annotations

import asyncio

from telemetry_nerd.core.claim_scope import BinOp, Leaf, Num, Unreadable, parse_expr
from telemetry_nerd.model.caveats import Caveat
from telemetry_nerd.model.time import format_duration

#: uncached metrics probed per query; an expression with more is read at the source's interval
MAX_SPACING_PROBES = 4


def expr_metrics(expr: str) -> tuple[list[str] | None, str]:
    """The metric names every selector of `expr` reads (sorted), or None and why not: an
    unreadable part or a selector without an exact name may read any series."""
    try:
        node = parse_expr(expr)
    except Unreadable as e:
        return None, f"the expression is not read ({e})"
    names: set[str] = set()
    stack = [node]
    while stack:
        n = stack.pop()
        if isinstance(n, BinOp):
            stack += [n.left, n.right]
        elif isinstance(n, Leaf):
            exact = [m.value for m in n.matchers if m.label == "__name__" and m.op == "="]
            if len(exact) != 1:
                return None, f"selector {n.expr} names no single metric"
            names.add(exact[0])
        elif not isinstance(n, Num):
            return None, f"part of the expression is not read ({getattr(n, 'why', n)})"
    if not names:
        return None, "the expression reads no metric"
    return sorted(names), ""


def mixed(src: object) -> bool:
    """A source whose jobs were measured at different series intervals (and not configured)."""
    jobs = getattr(src, "job_resolution_ms", None) or {}
    return (
        getattr(src, "resolution_origin", None) == "learned"
        and hasattr(src, "metric_spacing")
        and len(set(jobs.values())) > 1
    )


async def query_series_interval(src, expr: str, now_ms: int) -> tuple[int, dict | None]:
    """(series interval in ms, how it was chosen) for one query of `expr` on `src`. The
    provenance is None where there is no choice (one interval for every job, a configured or
    assumed one, a source that cannot measure per metric)."""
    source_ms = src.resolution_ms
    if not mixed(src):
        return source_ms, None
    by_job = ", ".join(
        f"{j or '(no job label)'} {format_duration(v)}"
        for j, v in sorted(src.job_resolution_ms.items())
    )

    def fallback(why: str) -> tuple[int, dict]:
        return source_ms, {
            "series_interval": format_duration(source_ms),
            "basis": "source",
            "why": f"the source's coarsest job ({by_job}): {why}",
        }

    names, why = expr_metrics(expr)
    if names is None:
        return fallback(why)
    uncached = [m for m in names if src.cached_metric_spacing(m, now_ms) is None]
    if len(uncached) > MAX_SPACING_PROBES:
        return fallback(
            f"{len(uncached)} metrics not measured yet, more than {MAX_SPACING_PROBES} per query"
        )
    found = await asyncio.gather(*(src.metric_spacing(m, now_ms) for m in names))
    for m, sp in zip(names, found, strict=True):
        if sp.ms is None:
            return fallback(f"{m}: {sp.why}")
    ms = min(max(sp.ms for sp in found), source_ms)
    return ms, {
        "series_interval": format_duration(ms),
        "basis": "metrics",
        "by_metric": {
            m: f"{format_duration(sp.ms)} ({sp.why})" for m, sp in zip(names, found, strict=True)
        },
        "why": (f"the coarsest of the expression's metrics; the source's jobs differ ({by_job})"),
    }


def interval_note(provenance: dict | None) -> Caveat | None:
    """The panel's note on the series interval chosen for a mixed source's query."""
    if not provenance:
        return None
    every = provenance["series_interval"]
    if provenance["basis"] == "metrics":
        metrics = "; ".join(f"{m} {v}" for m, v in provenance["by_metric"].items())
        msg = f"Read at a {every} series interval, {provenance['why']}: {metrics}."
    else:
        msg = f"Read at a {every} series interval, {provenance['why']}."
    return Caveat(code="series_interval", severity="info", message=msg, source="validator")
