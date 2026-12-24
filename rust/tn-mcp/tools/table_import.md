Import an external table (a CSV or parquet file, or CSV text) into the datastore as a
table dataset, for data that is not a telemetry source (e.g. a records export): run_code
reads it, its results can be cited. Imported data is evidence about itself, never about a
telemetry source: a finding citing it (or anything computed with it, telemetry inputs or
not) has scope.source="table" and scope.selector the table name (the result's `scope`).

name: lowercase letters, digits and _ (the table's name in run_code: tn.table(name)).
path: an absolute path on the daemon's machine to ONE .csv, .tsv, .parquet or .pq file
(format from the file's name; links are resolved, then only that regular file is read).
csv: CSV text instead of a path (at most 5 MiB). Exactly one of path or csv.
time_column: the column holding each record's time (timestamp, date, epoch ms or
ISO-8601 text with timezone): its range becomes the table's time range. Optional.
delimiter: CSV only, "," (default; ".tsv" files: tab), ";" or "tab".
description: what the table is and where it came from, kept with its provenance.
Limits: file 256 MiB, 5 000 000 rows, 500 columns, 1 GiB decoded; over a limit the import
is refused (over_limit), never truncated. Refusals open with their code: bad_name,
bad_path, not_found, unreadable, unsupported_format, over_limit, bad_table,
bad_time_column. Importing the same name and content again returns the stored dataset.

Then: run_code(code, inputs=["<dataset>"]) with tn.table("<name>") (polars); store
results with tn.put_table (counts per group, ratios with intervals) or tn.put (a series
over time_column); draw columns with plot_data(table={...}); cite a cell as
{kind: statistic, dataset, name: <column>, value, interval | exact | uncertainty_unknown,
method, params: {row: {<key column>: <value>}}}, as stored.
Returns {dataset, name, rows, columns ["name: type"], origin {path, resolved, sha256,
bytes, format, mtime}, time_range?, caveats?, cite, scope, reused?, same_name?}.
