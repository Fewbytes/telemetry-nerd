Delete closed workspace `id` permanently: IRREVERSIBLE. Only when the user asked for it;
closing (workspace_close) is the usual way to put one away. `confirm` must repeat `id`;
without it the refusal names what else cites the workspace (other workspaces, lessons,
catalog proposals), which a confirmed delete leaves pointing at nothing. Refused for the
Charts workspace and an open one (close it first). Its panels, findings, hypotheses,
threads, events, kernel, run directories and the datasets no other workspace uses are
removed; catalog links to its findings and gaps are dropped, catalog claims are kept.
Sessions working in it move to the most recently used open investigation. Returns
{deleted, title, removed: {panels, objects, events, datasets, run_dirs, catalog_pointers},
datasets_kept, cited_by (first 10), cited_by_total}.
