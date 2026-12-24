What `expr` normally looks like: 1h buckets over 30 days (T1 operating profile).
Computed on first use (panels you show are profiled in the background), cached, refreshed
daily; refresh=true recomputes now. Counters are profiled as rates; rate query windows widen to
the 1h step; quantile expressions are profiled as per-hour quantiles (never averaged).
Returns kind, coverage, robust range over hourly values (p0.5..p99.5, median, MAD),
envelope (robust tails of intra-hour min/max), absolute min/max, and per series the
seasonal model chosen by leave-one-out error (none | hour_of_day | hour_of_week, counted in the source's timezone: UTC unless source_connect set one)
with its amplitude and band width. Read the caveats: short_history, gaps,
low_n_tails, looks_like_counter, quantile_series.
