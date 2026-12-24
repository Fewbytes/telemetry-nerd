Find catalogued metrics. `query` matches name or description; `prefix` is a name
prefix (a family, e.g. node_cpu). `needs_review` keeps metrics nobody has interpreted yet
(no role from pack/claude/user) or whose claims conflict. Metrics this workspace already
queried come first (hot). Rows carry the winning type/unit/role/bounds and their origin.
A genuinely empty result (no match at all, not even partial) that still reads like a
USE/RED/Little's law role (telemetry-nerd-012: "latency", "errors", "queue depth", ...)
carries `suggest_instrumentation`: candidate roles, the metric name/type to add, and
`where` to add it. Not evidence the signal is absent (see the note); check `entities`
and `binding_suggest` before assuming nothing already covers it.
