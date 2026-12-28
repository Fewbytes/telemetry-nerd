Link two nodes of the debugging graph, e.g. graph_link(from="f_...", to="h_...",
relation="supports", to_status="confirmed"). Nodes are made on first mention. A hypothesis,
finding or gap id is a node of that kind; a panel or dataset id is an evidence node. Name a
symptom, assumption or evidence node in your own words by passing from_kind / to_kind (e.g.
to="checkout p99 above 2s", to_kind="symptom"): it gets an n_ id and your text as its label,
and the same text with the same kind names it again (as does its n_ id). Relations: supports
(finding or evidence -> hypothesis or assumption), refutes (the same, or -> finding or
evidence: refuting a refutation answers it), depends_on (hypothesis or assumption ->
assumption: if it fails the dependent goes stale), explains (hypothesis -> symptom or
hypothesis), blocked_by (hypothesis or assumption -> gap). to_status judges the target:
hypothesis proposed|confirmed|refuted|inconclusive|stale, assumption
assumed|confirmed|refuted|stale. Refuting a node marks every node that depends on it,
directly or through others, stale. Refused, with nothing changed, if the graph would
have a cycle, a confirmed hypothesis without a supports edge or with an unanswered
refutes edge (one no refutes edge points at), or a live node depending on a refuted
assumption. A repeated link is a no-op. Returns the whole graph, as graph_show, and
`linked` {from, to, relation}: the ids the link joined.
