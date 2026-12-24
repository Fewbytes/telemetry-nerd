Record what you have learned about metrics, up to 200 claims per call. Each claim:
{metric, field, value, confidence, basis}. field is one of type, unit, bounds (physical
limits: ≥0, [0,1], [0,100], none, or any numeric [lo,hi], ≥lo, ≤hi such as [100,599]),
additivity_series, additivity_time, role, description, histogram_family, thresholds ([{value, label,
tone bad|warn|info}]: known good/bad lines such as an SLO, drawn on the metric's charts), statistic
(count, count_below, sum, min, max, mean, ratio, median, percentile, truncated_mean,
mad, iqr — the mergeability table: only count/min/max/sum merge across time/series
directly, mean/ratio need the counts too, the rest never merge). Relations between
metrics (bounded_by, part_of, ...) go through catalog_relate.
`basis` (required) is one line saying what you checked; confidence is at most 0.9
(1.0 is reserved for the user). Writes are origin=claude: they never override a user
claim or a higher-ranked origin, and the result says whether each claim is now the
winner. Bad claims are rejected individually.
