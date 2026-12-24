Measure what a short time range (`window`) of raw samples says about catalogued metrics: negatives,
monotonic growth, counter resets, small decreases (a counter never does that). Writes
origin=stats claims (type counter/gauge when the evidence is strong, bounds >=0 to fill a
gap; never over a pack, Claude or user claim; typical_range = observed p1-p99 with
min/max for non-counters, descriptive and shown as a "typical range" y view, never a
bound) and files contradictions (a declared gauge
that only grows, a counter that decreases, negative values) as system findings.
Targets: `metrics`, else `prefix`, else the metrics this workspace already queried. Bounded:
<= 100 queries per call, a time budget, metrics scanned in the last day skipped, metrics
above the source's series cap skipped. A short time range only suggests: say so.
