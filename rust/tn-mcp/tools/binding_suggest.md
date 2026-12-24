Propose model bindings from what the catalog already knows (metric names, types, packs,
relations; nothing is queried from the source). kind: littles_law | RED | USE (default all).
key: a suggested scope key (http.server, node:cpu, k8s:container-cpu, ...) to narrow, or
the service/instance name to bind for (it is then used as the binding key). Returns
ranked suggestions: id, kind, key, roles {role: metric|null}, per-role `detail` (confidence,
basis [pack|naming|relation], form, expr hint: rate() for counters, histogram _sum/_count
and _bucket for latency, never a precomputed percentile while a histogram exists, plus
`alternatives` and `ambiguous`), `unfilled` roles with `suggest_instrumentation` (name,
type, why, and `where`: the entity/scope, plus a citation near a sibling metric's known
code location when catalog_context has found one), and join_on label hints (conventions:
verify against the series). Check the picks, then confirm with `binding_accept(id, basis)`
or `catalog_bind`.
