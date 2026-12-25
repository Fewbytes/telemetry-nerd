"""Infer a y-axis unit from Prometheus metric-name suffixes (telemetry-nerd-ch9).

Prometheus naming conventions make the unit a suffix of the metric name
(``_seconds``, ``_bytes``, ``_ratio``, ``_percent``), optionally wrapped by
the histogram/summary family (``_sum``, ``_bucket``, ``_count``, ``_total``).
This is a hint, not a catalog: the metric catalog (M3) will supply curated
units with real provenance later; until then this is honest best-effort.
"""

from __future__ import annotations

import re
from collections.abc import Callable

from telemetry_nerd.charts.mergeability import non_aggregatable
from telemetry_nerd.charts.name_facts import Facts, facts_from_name

_IDENT = re.compile(r"[a-zA-Z_:][a-zA-Z0-9_:]*")
_TOKEN = re.compile(r"[a-zA-Z_:][a-zA-Z0-9_:]*|[()]")
_STRING = re.compile(r'"[^"]*"|`[^`]*`|\'')

# PromQL/MetricsQL keywords and function names: identifiers that are never
# metric names, so they must not participate in suffix inference.
_KEYWORDS = {
    "and",
    "or",
    "unless",
    "atan2",
    "by",
    "without",
    "on",
    "ignoring",
    "group_left",
    "group_right",
    "offset",
    "bool",
    "start",
    "end",
    "sum",
    "avg",
    "min",
    "max",
    "count",
    "count_values",
    "stddev",
    "stdvar",
    "topk",
    "bottomk",
    "quantile",
    "group",
    "median",
    "rate",
    "irate",
    "resets",
    "changes",
    "increase",
    "delta",
    "idelta",
    "deriv",
    "predict_linear",
    "double_exponential_smoothing",
    "runs",
    "histogram_quantile",
    "histogram_count",
    "histogram_sum",
    "histogram_fraction",
    "histogram_avg",
    "histogram_stddev",
    "histogram_stdvar",
    "abs",
    "absent",
    "absent_over_time",
    "ceil",
    "floor",
    "round",
    "clamp",
    "clamp_max",
    "clamp_min",
    "scalar",
    "sgn",
    "sign",
    "sort",
    "sort_desc",
    "sort_by_label",
    "sort_by_label_desc",
    "sqrt",
    "exp",
    "ln",
    "log2",
    "log10",
    "deg",
    "rad",
    "pi",
    "time",
    "timestamp",
    "vector",
    "year",
    "month",
    "hour",
    "minute",
    "day_of_month",
    "day_of_week",
    "day_of_year",
    "days_in_month",
    "label_replace",
    "label_join",
    "info",
    "avg_over_time",
    "sum_over_time",
    "min_over_time",
    "max_over_time",
    "count_over_time",
    "quantile_over_time",
    "stddev_over_time",
    "stdvar_over_time",
    "present_over_time",
    "last_over_time",
    "mad_over_time",
}


Lookup = Callable[[str], Facts]


_COUNTER_SAFE = {
    "rate", "irate", "increase", "delta", "idelta", "deriv", "resets", "changes",
    "rollup_rate", "rollup_increase", "rollup_deriv", "histogram_quantile",
    "histogram_count", "histogram_sum", "count_over_time", "absent",
}  # fmt: skip


def raw_counters(expr: str, lookup: Lookup = facts_from_name) -> list[str]:
    """Counters used outside any rate-like call: a running total, not a signal."""
    calls: list[str | None] = []
    out: set[str] = set()
    prev: str | None = None
    for token in _TOKEN.findall(_STRING.sub(" ", expr)):
        if token == "(":
            calls.append(prev)
            prev = None
        elif token == ")":
            if calls:
                calls.pop()
            prev = None
        else:
            prev = token
            if (
                token not in _KEYWORDS
                and lookup(token).type == "counter"
                and not _COUNTER_SAFE.intersection(c for c in calls if c)
            ):
                out.add(token)
    return sorted(out)


def metric_names(expr: str) -> set[str]:
    """Identifiers in an expression that could be metric names (not keywords or functions).

    Over-approximates (label names are included); callers intersect with known metrics."""
    return {
        t for t in _TOKEN.findall(_STRING.sub(" ", expr)) if t not in "()" and t not in _KEYWORDS
    }


def nonaggregatable_metrics(
    expr: str, lookup: Callable[[str], Facts] = facts_from_name
) -> list[str]:
    """Metrics in `expr` whose catalog statistic claim says they must never be aggregated across
    time or series (percentile, median, MAD, ...): what a whole-dataset operation (fleet,
    seasonal, spc, spectrum, filter) would combine. Sorted, no duplicates."""
    return sorted({m for m in metric_names(expr) if non_aggregatable(lookup(m).statistic)})


#: functions/operators that actually combine values across time or series (spec §5 [H]/[SfE]);
#: pure counting/pass-through ops (count_over_time, last_over_time, present_over_time, the
#: `count` aggregator) are excluded: they report how many samples/series exist, not a merged
#: value, so they cannot mis-aggregate a non-mergeable statistic.
_MERGE_FUNCS = frozenset(
    {
        "sum", "avg", "min", "max", "stddev", "stdvar", "topk", "bottomk",
        "quantile", "count_values", "median", "group",
        "sum_over_time", "avg_over_time", "min_over_time", "max_over_time",
        "stddev_over_time", "stdvar_over_time", "quantile_over_time",
        "median_over_time", "mad_over_time",
    }
)  # fmt: skip


StatisticLookup = Callable[[str], Facts]

#: `sum by (region) (x)` puts the labels paren BEFORE the aggregator's argument paren, which
#: would otherwise make the token walk below lose track of which aggregator wraps `x` (the
#: by-clause's own "(" steals the slot). Label lists never nest parens, so stripping the whole
#: clause is safe and leaves `sum (x)` for the walk to see.
_BY_CLAUSE = re.compile(r"\b(?:by|without)\s*\([^()]*\)", re.IGNORECASE)
