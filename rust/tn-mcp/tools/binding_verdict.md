Per-signal verdicts for a USE / RED / Little's law binding: did each role move
against reference time ranges, how, when, and which golden signal moved first. Pass a panel
group id (`group`, from show_binding: its time range, step and matchers are used and its
roles get verdict badges), or kind + key of a confirmed binding, or a binding_suggest
`suggestion`. reference: previous (4 preceding time ranges) | day (7 previous days) | week
(4 previous weeks) | profile (the cached operating profile's seasonality picks day or
week) | auto (profile if cached, else previous). Per role: errors = the error share on
effective n (Wilson / binomial); latency = the share of requests above the reference's
~p95 bucket edge (from histograms; never averaged percentiles); rates, concurrency,
utilization, saturation = the per-step value; utilization near its bound is reported as
at_capacity. Two detectors per role (level over the time range vs the reference spread; CUSUM
episodes for onsets), Bonferroni over roles at family-wise `alpha`. Returns {reference,
family, roles {role: {status changed|no_change|insufficient|gap|error, direction,
pattern level|shift|blip|burst|sustained, onset {at, interval}, level, episodes,
evidence, source, ...}}, summary {moved, first, order, text}, variation}. Sources: a
changed role = special cause (undetermined when its data has measurement-system
issues), no change = common cause; the Little's law model_check carries its own.
Ordering is claimed only when onset intervals do not overlap ("simultaneous" otherwise).
