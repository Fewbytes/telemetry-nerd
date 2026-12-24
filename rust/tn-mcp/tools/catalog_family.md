Metric families, two kinds. A NAME GROUP is metrics sharing a name prefix, as
source_learn's `families` lists them (rpc_server, http_server, node_cpu):
catalog_family(family="rpc_server") returns its metrics. A NAME-TEMPLATE family encodes a
dimension in the name (airflow_ti_finish_*_removed); decide one: `confirm` (its members
really do share a metric) or `split` (unrelated metrics: dissolve it for good), e.g.
catalog_family(template="airflow_ti_finish_*_removed", action="confirm", basis="members
differ only in the task name"). No arguments LISTS both kinds (undecided templates first).
`family` is an alias of `template`; `source` defaults to "default". Deciding needs a
`basis`; you cannot change a family the user confirmed.
