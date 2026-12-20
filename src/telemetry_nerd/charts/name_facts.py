"""Unit, type and statistic a chart can state from a metric's name alone (tier 0, no catalog).

This is the UI layer's floor: a chart for a metric the catalog has never learned still gets a
unit and an aggregation guard from naming conventions. `catalog.rules` builds its T0 claims from
the same tables, so the convention has one source of truth.
"""

from __future__ import annotations

import re
from dataclasses import dataclass

RULE_PROVENANCE = "inferred from metric name"

#: Tempo/OTel span metrics carry seconds with no unit suffix
SPAN_METRICS_LATENCY = "traces_spanmetrics_latency"

SPAN_METRICS_RULE = "span-metrics convention"

_SUFFIX_UNITS = (
    ("_seconds", "s"),
    ("_milliseconds", "ms"),
    ("_microseconds", "us"),
    ("_nanoseconds", "ns"),
    ("_bytes", "B"),
    ("_hertz", "Hz"),
    ("_watts", "W"),
    ("_joules", "J"),
    ("_volts", "V"),
    ("_amperes", "A"),
    ("_celsius", "°C"),
    ("_ratio", "ratio"),
    ("_percent", "%"),
)

#: Prometheus percentile-gauge convention: `..._p99`, `..._p95`, `..._p999` (three digits for
#: p99.9). These carry a pre-computed quantile exactly like a summary's `quantile=` series and
#: must never be aggregated across time or instances (spec §5 [H], rule 4).
PERCENTILE_SUFFIX = re.compile(r"(?:^|_)p[0-9]{1,3}$")


@dataclass(frozen=True)
class Facts:
    """What a chart needs to know about a metric, and who vouches for it."""

    unit: str | None
    type: str | None
    unit_provenance: str | None
    #: mergeability table kind (charts.mergeability): drives aggregation guards
    statistic: str | None = None


def name_unit(n: str) -> tuple[str | None, str | None]:
    """(unit, rule id) from the name suffixes; `n` has dots already turned into underscores."""
    total = n.endswith("_total")
    base = n.removesuffix("_total")
    if base.endswith("_count"):
        return "count", "name:_count"  # observations, not the base unit
    for member in ("_sum", "_bucket"):
        if base.endswith(member):
            base = base.removesuffix(member)
            break
    for suffix, unit in _SUFFIX_UNITS:
        if base.endswith(suffix):
            return unit, f"name:{suffix}"
    return ("count", "name:_total") if total else (None, None)


def facts_from_name(name: str) -> Facts:
    """Rule-only facts: what a chart gets for a metric the catalog has never learned."""
    n = name.replace(".", "_")
    unit, _ = name_unit(n)
    kind: str | None = None
    if name == SPAN_METRICS_LATENCY:
        unit, kind = "s", "histogram"
    if n.endswith("_total"):
        kind = "counter"
    statistic: str | None = None
    if n.endswith("_sum"):
        statistic = "sum"
    elif n.endswith("_count"):
        statistic = "count"
    elif PERCENTILE_SUFFIX.search(n):
        statistic = "percentile"
    return Facts(unit, kind, RULE_PROVENANCE if unit else None, statistic)
