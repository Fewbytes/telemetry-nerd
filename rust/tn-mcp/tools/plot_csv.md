Draw CSV text YOU supply as a line panel in the shared workspace: no source query.

Same purpose as plot_data, for a table you hold as text. There is no file or URL input:
pass the CSV itself.

question is REQUIRED: what this graph answers.
csv: first row is the header; the delimiter is a comma (';' and tab are refused). A
column named ts, time or timestamp is the time axis (epoch milliseconds or ISO-8601
with timezone, strictly increasing); every other column is one line of finite numbers.
An empty cell is a missing value and shows as a gap. At most 5 MiB, 8 lines.
kind: "line" (the only form drawn so far). Circular and 3-D forms are never rendered, with
no override: such a kind fails with refused_form and nothing is drawn. For parts of a
whole, call again with kind="bar".
unit: optional y-axis unit, recorded as "provided by claude".
metric_type, bounds_lo, bounds_hi: optional type of what the numbers measure (counter,
gauge, histogram, summary...) and natural bounds, recorded as "asserted by claude".
compute: opt in to a compute-server feature by name. No compute server exists yet, so
any value fails with compute_unavailable; leave it out to draw the plain chart.
target="charts": draw on the Charts page instead of this session's workspace (see show).
Returns {panel, url, warnings, series}: series states "label: n=.., missing=.." per line,
missing being steps with no value (empty cells), which the coverage rug marks.

