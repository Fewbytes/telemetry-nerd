Delete archived workspace `id` permanently: IRREVERSIBLE. Only when the user asked
for it; archiving (workspace_update archived=true) is the usual way to put one away.
`confirm` must repeat `id`; without it the refusal names what else cites the
workspace (other workspaces, lessons, catalog proposals), which a confirmed delete
leaves pointing at nothing. Refused for the active workspace, the Charts workspace and
an unarchived one. Its panels, findings, hypotheses, threads, events, kernel, run
directories and the datasets no other workspace uses are removed; graph edges to its
objects and catalog links to its findings and gaps are dropped, catalog claims are
kept. Returns {deleted, title, removed: {panels, objects, events, datasets, run_dirs,
catalog_pointers, edges_elsewhere}, datasets_kept, cited_by (first 10),
cited_by_total}.
