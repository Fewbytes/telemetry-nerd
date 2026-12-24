Draw a USE / RED / Little's law metric set as ONE panel group: one time range and step,
linked crosshair and selection, a header naming the binding. Pass `kind` + `key` of a
confirmed binding (catalog_bind / binding_accept), or `suggestion` (a binding_suggest id,
e.g. RED:otel_http) to look before confirming. range: a duration back from now ("6h"),
else start/end. matchers {label: value} narrow every role (e.g. {"service_name": "cart"}).
Each role is drawn in the form its semantics call for: rates of counters; RED errors as
errors / requests with a Wilson 95% band (a separate error counter over the requests, or
the request metric split by the status matcher of the suggestion's expr hint; when no
status label is known pass error_matcher, e.g. 'status_code=~"5.."'); latency from a
histogram as its distribution (heatmap / percentile bands, never averaged percentiles);
utilization on its natural 0..1 axis; saturation with its bounded_by limit line;
concurrency as the gauge. Roles with more than 5 members are drawn as fleets; a missing
role is a gap card naming the instrumentation that would fill it. Label names in hints
are conventions: check `notes` and role errors. Returns {group, kind, key, range, step,
roles {role: {panel, metric, form, view, members, notes} | {gap, suggest} | {error}},
gaps}. Little's-law consistency is check_littles_law's job, not this view's.
