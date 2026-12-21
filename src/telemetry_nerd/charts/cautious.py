"""Cautious drawing when a line panel's metric type is unknown (card telemetry-nerd-t2e5.6).

The UI layer draws without a catalog (design-docs/ui-layer-and-compute-server.md). When nothing
says what the numbers are (no type from the caller, the catalog, the source or the metric name,
and an expression that does not fix it), the panel is drawn under the cautious model
(principle 16): whatever the plausible types allow.

- Possibly a percentile: never re-aggregated (principle 10). The line is served at its own step,
  no level-of-detail merge, so no drawn point is a mean of percentiles.
- Possibly a counter: drawn raw as given; when every series only rises, a note says the type is
  unknown and it may need rate(), instead of a guess.
- Unknown unit and absent bounds are handled where the axis is drawn (axis marked "unit unknown",
  no natural-bounds or reference range without a stated basis).

Pure: no I/O. The caller passes the facts it has."""

from __future__ import annotations

from collections.abc import Callable, Iterable
from dataclasses import dataclass
from itertools import pairwise

from telemetry_nerd.charts.mergeability import non_aggregatable
from telemetry_nerd.charts.name_facts import Facts
from telemetry_nerd.charts.units import metric_names

TYPE_UNDETERMINED = "type_undetermined"
POSSIBLY_COUNTER = "possibly_counter"

#: merge kinds (analysis.mergekind) whose expression fixes what a bucket holds (a rate, a window
#: count, an extreme, a quotient, a percentile): the drawn values' type is known from the expression
_EXPRESSION_TYPED: frozenset[str] = frozenset(
    {"time_mean", "sum", "max", "min", "ratio", "quantile"}
)


@dataclass(frozen=True)
class TypeCaution:
    """`undetermined`: nothing says what the values are, so the panel is drawn under the cautious
    model; `basis`: why (or what determined it). `mergeable`: whether level of detail may merge
    buckets across time (never for an undetermined type, nor for a known percentile-like
    statistic: principle 10)."""

    undetermined: bool
    basis: str
    mergeable: bool = True


def type_caution(
    *,
    asserted_type: str | None,
    representation: str,
    expr: str | None,
    merge: str,
    lookup: Callable[[str], Facts] | None,
) -> TypeCaution:
    """Whether a line panel's metric type is undetermined.

    `asserted_type`: the type the caller vouched for (show / plot_data metric_type). `expr`: the
    source expression, None for data with no expression (caller-supplied, a code output).
    `lookup`: the catalog's (or the name rules') facts for a metric name; None where names say
    nothing (an Elasticsearch field path)."""
    if asserted_type:
        return TypeCaution(False, f"type {asserted_type}, stated by the caller")
    if representation != "bucket_agg":
        return TypeCaution(False, f"representation {representation}")
    if expr is None:
        return TypeCaution(
            True, "no type from the caller, and the data has no source to ask", mergeable=False
        )
    if merge in _EXPRESSION_TYPED:
        return TypeCaution(False, "fixed by the expression")
    if lookup is not None:
        for name in sorted(metric_names(expr)):
            facts = lookup(name)
            if non_aggregatable(facts.statistic):
                return TypeCaution(False, f"{name}: a {facts.statistic}", mergeable=False)
            if facts.type or facts.statistic:
                return TypeCaution(False, f"{name}: {facts.type or facts.statistic}")
    return TypeCaution(
        True,
        "no type from the caller, the catalog, the source or the metric name",
        mergeable=False,
    )


def only_rises(series: Iterable[Iterable[float | None]]) -> bool:
    """Every series never falls between consecutive values and rises overall (at least 3 values):
    the shape of a counter's running total. False for no series."""
    seen = False
    for values in series:
        xs = [v for v in values if v is not None]
        if len(xs) < 3 or xs[-1] <= xs[0]:
            return False
        if any(b < a for a, b in pairwise(xs)):
            return False
        seen = True
    return seen


def caution_messages(caution: TypeCaution, rises: bool, supplied: bool) -> list[tuple[str, str]]:
    """(code, message) of the notes an undetermined panel carries; none when the type is known."""
    if not caution.undetermined:
        return []
    out = [
        (
            TYPE_UNDETERMINED,
            (
                f"Type undetermined ({caution.basis}): drawn under the cautious model. It may be "
                "a percentile, so nothing is merged across time: every point is at its own step."
            ),
        )
    ]
    if rises:
        fix = (
            "difference it into a per-interval rate before drawing"
            if supplied
            else "chart rate(...[$__rate_interval]) to see what happens per second"
        )
        out.append(
            (
                POSSIBLY_COUNTER,
                (
                    "Type unknown, may need rate(): every series only rises, like a counter's "
                    f"running total, so it is drawn raw. If it is a counter, {fix}."
                ),
            )
        )
    return out
