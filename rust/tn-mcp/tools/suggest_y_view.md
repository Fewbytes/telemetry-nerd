Offer the user another y-axis view of a time-series or fleet panel; the USER picks.
(A fleet panel takes zero, data, reference, natural-bounds and band; not log, indexed or meaningful.)

mode: zero (include 0), data (fit the data), meaningful (percentile panels: range
only over buckets with n >= n_min, so a faded low-n outlier does not squash the
real values), band (lo..hi), typical (the metric's observed p1-p99 from catalog_scan:
descriptive, spikes beyond it are counted, never hidden), log (all values must be > 0; good when data spans
more than 2 decades), indexed (needs baseline: window = each series' own mean over the time range,
previous/week = the same series point by point; log axis, 1 centred; THE way to compare
series of different scales, never a dual axis). label: short button text (<=40 chars). reason: ONE line
shown to the user, e.g. "one n=13 bucket at 34 s squashes the 0.4-1.3 s p95".
At most 4 per panel; same label replaces; replace=true clears the others.
Never a second y-axis: for p50 vs p99 on separate scales, show two panels.
Returns {panel, view, warnings}. The user's choice arrives as ambient
panel.y_view_selected.
