"""Mergeability table for statistics (spec §5 [SfE]/[H]): which ones may be aggregated across
time or across series, and which must never be.

From `docs/telemetry-graphing-guide.md` §5:

| statistic | mergeable | robust | aggregate across time/series? |
|---|---|---|---|
| count, count_below(X) | yes | yes | sum |
| ratio_below(X) | only with total count | yes | ratio of sums, never mean of ratios |
| mean | only with count | no | count-weighted |
| min / max | yes | no | min / max |
| median, percentile, truncated mean, MAD, IQR | no | yes | forbidden |

Prometheus summary `quantile=` series and exported p99-style gauges are the `percentile` case:
catalog T0 rules (`catalog.rules`) mark them so, and this module is the validator that rejects
aggregating them (and generalizes the rejection to every non-mergeable statistic, not only
percentiles).
"""

from __future__ import annotations

from typing import Literal

Mergeability = Literal["mergeable", "needs_counts", "non_mergeable"]

#: mergeable only via this exact combining operator; any other op loses information
#: (e.g. avg of maxima is not the maximum, avg of sums double counts nothing but is still
#: not what "sum" means structurally)

#: mergeable only when combined with the per-series/per-bucket observation count; the named
#: op is the one honest way to do it (spec: "count-weighted" mean, "ratio of sums" for ratios)

#: never mergeable: recompute from the merged histogram/raw data instead of combining the
#: already-computed statistic
NON_MERGEABLE = frozenset({"median", "percentile", "truncated_mean", "mad", "iqr"})

#: the caveat code on a dataset that was charted over an aggregated percentile on request

#: the canonical caveat text (spec §5 [H], Hartmann SREcon19 EMEA): averaging already-computed
#: percentiles is badly wrong in practice. Exact numbers are a regression fixture — don't
#: round them differently in two places.


#: PromQL/MetricsQL `*_over_time` spellings mean the same combining operator across time as
#: their bare counterpart means across series (`sum_over_time` : `sum` :: merges by adding).
#: Callers may pass either spelling; `check_aggregation` normalizes through this table.


def non_aggregatable(statistic: str | None) -> bool:
    """True when this statistic must never be aggregated across time or series at all."""
    return statistic is not None and statistic in NON_MERGEABLE
