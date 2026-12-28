Change a hypothesis status (proposed, supported, refuted, inconclusive), e.g.
hypothesis_update(hypothesis="h_…", status="refuted") (`id` works for `hypothesis`).
Refuted ones stay visible. `supported` is refused unless the statement names a concrete
subject (a service/resource label value or metric the workspace has queried), a finding
with stance=for backs it, and an alternative was considered: another hypothesis refuted
or inconclusive, or alternatives_considered (which alternatives, how ruled out).
`refuted` is refused unless a finding with stance=against is linked to it, or `reason`
says what rules it out (cite the findings); `inconclusive` needs a linked finding, a
reason or a note saying why. The reason is stored with the status.

`hidden` (fygk) puts a hypothesis aside without a verdict, e.g. hypothesis_update(
hypothesis="h_b…", hidden=true, hidden_reason="duplicate of h_a…") — a duplicate, off-topic,
superseded or decoy hypothesis you want off the active board without claiming it is
true or false (that is `status`). Reversible (hidden=false brings it back); it is never
deleted, evidence links to it keep working, and workspace_get's hypothesis count still
includes it (just not in the active list, unless a finding still cites it). `status` and
`hidden` may be given together or separately; `hidden_reason` is never read as (and
never satisfies) the evidence-based `reason` a refuted/inconclusive status needs, and
vice versa — a housekeeping note is not evidence (principle 13).

`link` adds existing findings to this hypothesis after the fact, each with a stance, e.g.
hypothesis_update(hypothesis="h_b…", link=[{"finding": "f_…", "stance": "against"}]): for a
finding recorded before the hypothesis existed or linked to another one only. Applied before `status`, so it can be
given with status="refuted". A finding cannot be both for and against one hypothesis.
Returns {hypothesis, linked?, status?, hidden?}.
