Record a scoped, evidenced claim. scope: {source, selector, start, end, step,
aggregation?, baseline_start?, baseline_end?} (times: now-2h, epoch ms, ISO; `range`:
[start, end] works too; the fields may also be passed flat, beside claim). aggregation
defaults to "as written in scope.selector".
evidence: [{kind: panel, panel} | {kind: annotation, annotation} |
{kind: statistic, dataset, name, value, method, interval: [lo, hi] | exact: true |
uncertainty_unknown: true, source?} | {kind: citation, workspace_id, id}]. A citation names an
object of another workspace (an earlier investigation's finding or panel): context recorded
with the finding, not evidence for it; deleting that workspace then names this finding. Short forms: "p_…", "a_…", or "d_…" (read as the one
panel drawing that dataset); {"panel": "p_…", "annotation": "a_…"} (one item per ref);
{kind: annotation, id: "a_…"}. A dataset alone is not evidence: draw it (show) or cite a
statistic. A table dataset (table_import, tn.put_table) is cited cell by cell: name =
the column, params.row = {key column: value} naming one row, value and interval / exact
/ uncertainty_unknown as stored; a finding citing table data has scope.source="table"
and scope.selector the table name (imported data is evidence about itself, never about
a telemetry source; mixing the two is refused: imported_data_scope). Pass an op's evidence statistic as is: its
`source` (common_cause | special_cause | measurement_system | undetermined) says what
the variation is attributed to; never relabel it (a source contradicting the op's
label is refused; one no op gave is flagged source_unverified). hypotheses: the hypotheses this
finding bears on, one stance each: [{"id": "h_a…", "stance": "for"}, {"id": "h_b…",
"stance": "against"}] (one observation may back one cause and rule out another);
hypothesis + stance (for|against) is the one-link form. Coverage of the time range is checked per evidence series that
scope.selector's label matchers name (e.g. up{pod="x"} for a claim about one pod);
write it as PromQL (sum by (code) (rate(x{svc="a"}[5m])) or x{svc="a"}).
Every entity the claim names (service, pod, job... values) must be covered by the
cited evidence: refused otherwise, with the datasets that hold them; or pass scope_note
saying why the claim reaches beyond its evidence (flagged beyond_evidence).
Returns {finding, url, scope: {status covered|beyond_evidence|undetermined, ...},
uncertainty?: [{evidence, flag, message}], sources?, source_flags?, citable_statistics?,
cite?, read_as?}: what the server derived (scope against evidence, uncertainty unknown /
lower bound, variation sources: taken from the op that emitted a statistic, or
undetermined; citable_statistics: labelled op statistics of the cited panels' datasets,
to cite as is; read_as: how a short form was read); report them with the finding.
