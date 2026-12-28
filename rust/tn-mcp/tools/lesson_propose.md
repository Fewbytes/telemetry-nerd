PROPOSE a methodology lesson for later sessions (the user approves it in the UI).
text: one actionable sentence ("for checkout, split latency by region before reading
p95: one region carries the tail").
scope (required): {source, service?, metric_family?, labels?} where it applies.
evidence (required): the findings/panels (f_…, p_…) it comes from.
The scope is NEVER broader than the evidence: at least one cited item must cover all
of it (evidence about service_name="checkout" carries a checkout lesson, not a
source-wide one; two services are not "the source"); refused with what each item
covers (lesson_beyond_evidence). metric_family (a prefix or * glob) narrows it to one
metric family; without it the lesson applies across the scope's metrics.
expires: a duration (90d) or date (2027-03-01); default 180 days, at most 2 years.
Returns {lesson, scope_check: {covered_by, partial}}.
