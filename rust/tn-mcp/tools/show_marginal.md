Show a marginal histogram beside a time-series panel: the current time range's value
distribution vs a reference time range, on the panel's own y scale. reference: previous
(time range of equal length just before), week (same time range 7 days earlier) or profile (the
metric's operating profile: its hourly values in the same hours of the day/week the
time range covers; both sides are HOURLY means; plain series with a step of at most 1h,
never percentiles or histograms).
Histogram-backed panels compare OBSERVATIONS (requests); plain series compare
per-step values (scrape samples, NOT requests): say which when you cite it, with n.
reason: one line shown to the user. off=true hides it. The marginal is a compute feature:
this call is the opt-in; with no compute server attached it fails with compute_unavailable.
Returns {basis, what, n, datasets}:
the reference datasets are normal handles (e.g. fraction_over on the distribution one).
