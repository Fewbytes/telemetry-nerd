Record a hypothesis to test, naming its concrete subject. scope (optional): where it
applies, in a finding scope's shape: {selector, start, end, source?, step?,
aggregation?} (`range`: [start, end] works too), e.g. {"selector":
"traces_span_metrics_calls_total{service_name="payment"}", "start": "now-1h",
"end": "now"}; its selector's services and metrics count as the hypothesis' subjects.
Prose ("payment, checkout; 14:30-15:00Z") is stored as text, shown, not checked.
Returns {hypothesis: id, scope?, read_as?}.
