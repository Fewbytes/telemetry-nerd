"""Plot mode input: numbers handed over by the caller (Claude), parsed once into a `PlotTable`.

Spec: design-docs/visualization-service-for-claude.md sections 2.2 to 2.4. Everything after
the parsers takes the validated `PlotTable`, never the raw JSON. A failure raises
`PlotTableError` with a stable `reason`; a limit is refused, never truncated (principle 4).

Reasons the spec lists for time axes, CSV, kinds and forms (`ts_*`, `grid_*`, `csv_*`,
`unknown_kind`, `kind_shape_mismatch`, `refused_form`) join `PlotReason` with the card that
raises them."""

from __future__ import annotations

import math
import re
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from enum import StrEnum
from itertools import pairwise

from telemetry_nerd.charts.spec import LINE_SERIES_BUDGET, MAX_WINDOWS
from telemetry_nerd.model.time import parse_iso_time

# Limits of spec 2.3: one source of truth, echoed in every over_limit message.
MAX_SERIES_PER_PANEL = 8
MAX_POINTS_PER_TIME_SERIES = 100_000
MAX_VALUES_PER_SAMPLE = 1_000_000
MAX_BARS = 50
MAX_MATRIX_SIDE = 100  # rows and columns of a heatmap matrix
MAX_CSV_BYTES = 5 * 1024 * 1024
MAX_LABEL_CHARS = 80

# Spec section 4: a hard rule with no flag or override. The only file under src/ and ui/src that may
# name these forms; tests/unit/test_no_pie_guard.py scans for any other.
PIE_LIKE_KINDS = frozenset({"pie", "donut", "doughnut", "radial", "sunburst", "3d_pie"})
PIE_REFUSAL = (
    "Pie charts are never rendered: angle and area are read less accurately than length, and "
    "slices are hard to compare. Use `kind=bar` (sorted, zero baseline) for parts of a whole."
)
DRAWABLE_KINDS = ("line",)
# Kinds plot_data draws as a cumulative view of caller columns (core.sample_cumulative); each is
# also the name of the mark that draws it.
CUMULATIVE_KINDS = ("ecdf", "qq", "quantile_curve", "ccdf")
# Every kind of caller sample (service.plot_cumulative); plot_csv and plot_inline do not take them.
SAMPLE_PLOT_KINDS = ("histogram", *CUMULATIVE_KINDS)
# Kinds plot_data draws as bars of caller columns with row labels (core.sample_bar); both are the
# `bar` mark, bar_grouped with 2..MAX_WINDOWS columns.
BAR_KINDS = ("bar", "bar_grouped")
TIME_COLUMN_NAMES = frozenset({"ts", "time", "timestamp"})

ANONYMOUS_COLUMN = "values"
MATRIX_COLUMN_PREFIX = "c"


class PlotReason(StrEnum):
    EMPTY = "empty"
    RAGGED = "ragged"
    NOT_FINITE = "not_finite"
    DUPLICATE_LABEL = "duplicate_label"
    MISSING_LABEL = "missing_label"
    OVER_LIMIT = "over_limit"
    TS_NOT_INCREASING = "ts_not_increasing"
    TS_UNPARSEABLE = "ts_unparseable"
    CSV_UNSUPPORTED_DELIMITER = "csv_unsupported_delimiter"
    CSV_MALFORMED = "csv_malformed"
    KIND_SHAPE_MISMATCH = "kind_shape_mismatch"
    UNKNOWN_KIND = "unknown_kind"
    REFUSED_FORM = "refused_form"
    COMPUTE_UNAVAILABLE = "compute_unavailable"
    NOT_POSITIVE = "not_positive"
    BAD_INTERVAL = "bad_interval"


class PlotTableError(ValueError):
    """Invalid caller data; `reason` is the stable code, `str(e)` the sentence for the caller,
    which opens with the code so the caller can branch on it."""

    def __init__(self, reason: PlotReason, message: str) -> None:
        super().__init__(f"{reason.value}: {message}")
        self.reason = reason


@dataclass(frozen=True)
class PlotColumn:
    label: str
    values: tuple[float | None, ...]  # None is a missing value (JSON null)


@dataclass(frozen=True)
class PlotTable:
    columns: tuple[PlotColumn, ...]
    row_labels: tuple[str, ...] | None  # one per row (bar category, matrix row), if supplied
    time_ms: tuple[int, ...] | None = None  # one per row, strictly increasing: a time axis

    @property
    def row_count(self) -> int:
        return len(self.columns[0].values)


def parse_plot_array(values: object, labels: object = None) -> PlotTable:
    """`[1.2, 3.4, ...]`: one anonymous column named `values`."""
    return parse_plot_columns({ANONYMOUS_COLUMN: values}, labels)


def parse_plot_columns(
    columns: Mapping[str, object],
    labels: object = None,
    time_column: bool = False,
    max_columns: int = MAX_SERIES_PER_PANEL,
    unequal_lengths: bool = False,
) -> PlotTable:
    """`{"a": [...], "b": [...]}`: every column the same length (unless `unequal_lengths`, for
    samples that are compared, not paired); keys are the labels.
    `time_column` says one of them is the time axis, so it does not count against the series limit;
    its cells may also be ISO-8601 strings with timezone."""
    if not columns:
        raise PlotTableError(PlotReason.EMPTY, "data holds no columns")
    time_label = time_column_label(list(columns)) if time_column else None
    check_column_count(len(columns) - time_column, max_columns)
    parsed: list[PlotColumn] = []
    for label, raw in columns.items():
        check_label(label, f"column {label!r}", [c.label for c in parsed])
        if not isinstance(raw, Sequence) or isinstance(raw, str):
            raise PlotTableError(
                PlotReason.NOT_FINITE, f"column {label!r} must be a list of numbers"
            )
        if not raw:
            raise PlotTableError(PlotReason.EMPTY, f"column {label!r} is empty")
        if len(raw) > MAX_VALUES_PER_SAMPLE:
            raise over_limit("values per column", MAX_VALUES_PER_SAMPLE, len(raw), label)
        cell = time_cell if label == time_label else number
        parsed.append(
            PlotColumn(
                label, tuple(cell(v, f"column {label!r}, index {i}") for i, v in enumerate(raw))
            )
        )
    lengths = {len(c.values) for c in parsed}
    if len(lengths) > 1 and not unequal_lengths:
        detail = ", ".join(f"{c.label!r} has {len(c.values)}" for c in parsed)
        raise PlotTableError(PlotReason.RAGGED, f"columns differ in length: {detail}")
    return PlotTable(tuple(parsed), _row_labels(labels, len(parsed[0].values)))


def parse_plot_matrix(
    rows: object,
    labels: object = None,
    columns: object = None,
    time_column: bool = False,
    max_columns: int = MAX_SERIES_PER_PANEL,
) -> PlotTable:
    """`[[...], [...]]`: rows of equal length. `labels` name the rows, `columns` the columns
    (default `c0, c1, ...`). `time_column` says the first column is the time axis, so it does not
    count against the series limit; its cells may also be ISO-8601 strings with timezone."""
    if not isinstance(rows, Sequence) or isinstance(rows, str) or not rows:
        raise PlotTableError(PlotReason.EMPTY, "matrix holds no rows")
    for r, row in enumerate(rows):
        if not isinstance(row, Sequence) or isinstance(row, str):
            raise PlotTableError(PlotReason.NOT_FINITE, f"matrix row {r} must be a list of numbers")
    width = len(rows[0])
    if width == 0:
        raise PlotTableError(PlotReason.EMPTY, "matrix row 0 is empty")
    for r, row in enumerate(rows):
        if len(row) != width:
            raise PlotTableError(
                PlotReason.RAGGED, f"matrix row {r} has {len(row)} values, row 0 has {width}"
            )
    check_column_count(width - time_column, max_columns)
    if len(rows) > MAX_VALUES_PER_SAMPLE:
        raise over_limit("values per column", MAX_VALUES_PER_SAMPLE, len(rows), None)
    names = _column_names(columns, width)
    parsed: list[PlotColumn] = []
    for c, name in enumerate(names):
        check_label(name, f"column {c}", [p.label for p in parsed])
        cell = time_cell if time_column and c == 0 else number
        values = tuple(cell(row[c], f"column {name!r}, row {r}") for r, row in enumerate(rows))
        parsed.append(PlotColumn(name, values))
    return PlotTable(tuple(parsed), _row_labels(labels, len(rows)))


def _column_names(columns: object, width: int) -> list[str]:
    if columns is None:
        return [f"{MATRIX_COLUMN_PREFIX}{c}" for c in range(width)]
    names = _string_list(columns, "columns")
    if len(names) != width:
        raise PlotTableError(
            PlotReason.RAGGED, f"columns has {len(names)} labels for {width} matrix columns"
        )
    return names


def _row_labels(labels: object, row_count: int) -> tuple[str, ...] | None:
    if labels is None:
        return None
    names = _string_list(labels, "labels")
    if len(names) != row_count:
        raise PlotTableError(
            PlotReason.RAGGED, f"labels has {len(names)} entries for {row_count} rows"
        )
    seen: list[str] = []
    for i, name in enumerate(names):
        check_label(name, f"labels[{i}]", seen)
        seen.append(name)
    return tuple(names)


def _string_list(raw: object, what: str) -> list[str]:
    if not isinstance(raw, Sequence) or isinstance(raw, str):
        raise PlotTableError(PlotReason.MISSING_LABEL, f"{what} must be a list of strings")
    for i, name in enumerate(raw):
        if not isinstance(name, str):
            raise PlotTableError(PlotReason.MISSING_LABEL, f"{what}[{i}] must be a string")
    return list(raw)


def check_label(label: str, where: str, taken: Sequence[str]) -> None:
    if not label.strip():
        raise PlotTableError(PlotReason.MISSING_LABEL, f"{where} has a blank label")
    if len(label) > MAX_LABEL_CHARS:
        raise over_limit("label length", MAX_LABEL_CHARS, len(label), label[:MAX_LABEL_CHARS])
    if label in taken:
        raise PlotTableError(PlotReason.DUPLICATE_LABEL, f"label {label!r} is used twice ({where})")


def check_column_count(count: int, maximum: int = MAX_SERIES_PER_PANEL) -> None:
    if count > maximum:
        raise over_limit("series (columns) per panel", maximum, count, None)


def check_matrix_rows(table: PlotTable) -> None:
    if table.row_count > MAX_MATRIX_SIDE:
        raise over_limit("matrix rows", MAX_MATRIX_SIDE, table.row_count, None)


def check_line_series_count(count: int) -> None:
    """Spec 3: a line plot holds at most `LINE_SERIES_BUDGET` lines; up to the panel limit the
    caller is told to split, past it the count is over the limit."""
    check_column_count(count)
    if count > LINE_SERIES_BUDGET:
        raise PlotTableError(
            PlotReason.OVER_LIMIT,
            f"{count} lines in one plot, the limit is {LINE_SERIES_BUDGET}: call plot_data once "
            f"per group of at most {LINE_SERIES_BUDGET} series (small multiples) and keep the "
            f"same y-range on each so they compare",
        )


def time_column_index(labels: Sequence[str]) -> int:
    """The column named ts, time or timestamp, else the first."""
    named = [i for i, label in enumerate(labels) if label.lower() in TIME_COLUMN_NAMES]
    if len(named) > 1:
        raise PlotTableError(PlotReason.DUPLICATE_LABEL, "data has more than one time column")
    return named[0] if named else 0


def time_column_label(labels: Sequence[str]) -> str:
    return labels[time_column_index(labels)]


def with_time_axis(table: PlotTable) -> PlotTable:
    """The table with its time column (named ts, time or timestamp, else the first column) moved
    to `time_ms`. Values are epoch milliseconds, whole numbers, strictly increasing."""
    at = time_column_index([c.label for c in table.columns])
    time = table.columns[at]
    stamps: list[int] = []
    for r, v in enumerate(time.values):
        if v is None or v != int(v):
            raise PlotTableError(
                PlotReason.TS_UNPARSEABLE,
                f"time column {time.label!r}, row {r}: {v!r} is not epoch milliseconds",
            )
        stamps.append(int(v))
    for r, (a, b) in enumerate(pairwise(stamps), start=1):
        if b <= a:
            raise PlotTableError(
                PlotReason.TS_NOT_INCREASING,
                f"time column {time.label!r}, row {r} does not increase",
            )
    rest = table.columns[:at] + table.columns[at + 1 :]
    if not rest:
        raise PlotTableError(PlotReason.EMPTY, "data has a time column but no value column")
    return PlotTable(rest, table.row_labels, tuple(stamps))


def number(raw: object, where: str) -> float | None:
    if raw is None:
        return None
    if isinstance(raw, bool) or not isinstance(raw, int | float) or not math.isfinite(raw):
        raise PlotTableError(
            PlotReason.NOT_FINITE,
            f"{where}: {raw!r} is not a finite number (use null for a missing value)",
        )
    return float(raw)


def time_cell(raw: object, where: str) -> float | None:
    """A time-column cell: epoch milliseconds, or an ISO-8601 string with timezone."""
    if not isinstance(raw, str):
        return number(raw, where)
    try:
        return float(parse_iso_time(raw))
    except ValueError as e:
        raise PlotTableError(PlotReason.TS_UNPARSEABLE, f"{where}: {e}") from e


def over_limit(limit: str, maximum: int, received: int, column: str | None) -> PlotTableError:
    target = f" in column {column!r}" if column is not None else ""
    return PlotTableError(
        PlotReason.OVER_LIMIT, f"{limit}: limit is {maximum}, received {received}{target}"
    )


def check_kind(kind: str) -> None:
    """Refuse a pie-like `kind` (never mapped to bar: the caller re-issues with `kind=bar`) and any
    kind that cannot be drawn yet. Keys on `kind` only; the question text is not inspected."""
    if kind.strip().lower() in PIE_LIKE_KINDS:
        raise PlotTableError(PlotReason.REFUSED_FORM, PIE_REFUSAL)
    if kind not in DRAWABLE_KINDS:
        raise PlotTableError(
            PlotReason.UNKNOWN_KIND, f"kind {kind!r} is not drawable; supported: {DRAWABLE_KINDS}"
        )


def check_compute_opt_in(compute: str | None) -> None:
    """Spec design-docs/ui-layer-and-compute-server.md 4.3: a call naming a compute feature opts
    in, and no compute server exists yet, so it is refused rather than drawn plain. A call without
    `compute` is never touched."""
    if compute is not None:
        raise PlotTableError(
            PlotReason.COMPUTE_UNAVAILABLE,
            f"compute={compute!r} needs a compute server and none is reachable; "
            "drop the `compute` field to draw the plain chart.",
        )


def check_cumulative_shape(kind: str, table: PlotTable) -> None:
    """Spec 3: at most `MAX_WINDOWS` samples compared, and a Q-Q plot takes exactly two."""
    check_column_count(len(table.columns), MAX_WINDOWS)
    if kind == "qq" and len(table.columns) != 2:
        raise PlotTableError(
            PlotReason.KIND_SHAPE_MISMATCH,
            f"qq plots the quantiles of one column against another: it needs exactly 2 columns, "
            f"got {len(table.columns)}",
        )


def check_bar_shape(kind: str, table: PlotTable) -> None:
    """Spec 3: bars need a label each (at most `MAX_BARS`); `bar` is one column, `bar_grouped`
    2 to `MAX_WINDOWS` columns sharing the labels."""
    if table.row_labels is None:
        raise PlotTableError(PlotReason.MISSING_LABEL, f"{kind} needs labels: one per bar")
    if table.row_count > MAX_BARS:
        raise over_limit("bars per bar chart", MAX_BARS, table.row_count, None)
    count = len(table.columns)
    if kind == "bar" and count != 1:
        raise PlotTableError(
            PlotReason.KIND_SHAPE_MISMATCH,
            f"bar draws one column, got {count}: use kind=bar_grouped to compare columns",
        )
    if kind == "bar_grouped":
        check_column_count(count, MAX_WINDOWS)
        if count < 2:
            raise PlotTableError(
                PlotReason.KIND_SHAPE_MISMATCH,
                "bar_grouped needs 2 to 4 columns: use kind=bar for one",
            )


BAR_SCALES = ("linear", "ratio")


def check_bar_values(
    table: PlotTable, scale: str, intervals: Mapping[str, object] | None
) -> dict[str, list[tuple[float, float] | None]] | None:
    """Bars of `scale` "ratio" (the caller says the values are ratios: a / b, now / baseline) need
    every value > 0, for a log axis centred on 1. `intervals` maps a column to one [lo, hi] or null
    per row: finite, lo <= value <= hi, null where the value is null, > 0 for ratios. Returns
    them as tuples, or None. Raises PlotTableError naming the column and row."""
    if scale not in BAR_SCALES:
        raise PlotTableError(
            PlotReason.KIND_SHAPE_MISMATCH,
            f"scale must be one of {', '.join(BAR_SCALES)}, got {scale!r}",
        )
    ratio = scale == "ratio"
    labels = table.row_labels or ()
    if ratio:
        for c in table.columns:
            for i, v in enumerate(c.values):
                if v is not None and v <= 0:
                    raise PlotTableError(
                        PlotReason.NOT_POSITIVE,
                        f"scale=ratio needs values > 0 (a ratio of positive amounts); column "
                        f"{c.label!r}, row {i} ({labels[i] if i < len(labels) else i}) is {v:g}",
                    )
    if intervals is None:
        return None
    by_label = {c.label: c for c in table.columns}
    out: dict[str, list[tuple[float, float] | None]] = {}
    for name, raw in intervals.items():
        column = by_label.get(name)
        if column is None:
            raise PlotTableError(
                PlotReason.BAD_INTERVAL,
                f"intervals names column {name!r}, which data does not have "
                f"(columns: {', '.join(by_label)})",
            )
        if not isinstance(raw, Sequence) or isinstance(raw, str) or len(raw) != table.row_count:
            raise PlotTableError(
                PlotReason.BAD_INTERVAL,
                f"intervals[{name!r}] needs one [lo, hi] or null per row ({table.row_count})",
            )
        rows: list[tuple[float, float] | None] = []
        for i, pair in enumerate(raw):
            v = column.values[i]
            if pair is None:
                rows.append(None)
                continue
            where = f"intervals[{name!r}] row {i}"
            if v is None:
                raise PlotTableError(
                    PlotReason.BAD_INTERVAL,
                    f"{where}: the value is null, so the interval must be null",
                )
            if (
                not isinstance(pair, Sequence)
                or isinstance(pair, str)
                or len(pair) != 2
                or not all(isinstance(x, int | float) and math.isfinite(x) for x in pair)
            ):
                raise PlotTableError(
                    PlotReason.BAD_INTERVAL, f"{where} must be [lo, hi] of finite numbers"
                )
            lo, hi = float(pair[0]), float(pair[1])
            if not lo <= v <= hi:
                raise PlotTableError(
                    PlotReason.BAD_INTERVAL,
                    f"{where}: [{lo:g}, {hi:g}] does not hold the value {v:g}",
                )
            if ratio and lo <= 0:
                raise PlotTableError(
                    PlotReason.NOT_POSITIVE, f"{where}: a ratio interval needs lo > 0, got {lo:g}"
                )
            rows.append((lo, hi))
        out[name] = rows
    return out


RATIO_ON_ZERO_BASELINE = "ratio_on_zero_baseline"
# Whole tokens (never substrings: "x" in "max", "index" in an Elasticsearch index name). The unit
# is a short label, so more of its words say "ratio"; a question's "vs" or "index" usually
# compares or names amounts ("p50 vs p99 per service", "documents per index"), so only these.
_UNIT_RATIO_WORDS = frozenset(
    {"ratio", "ratios", "x", "×", "vs", "versus", "index", "indexed", "change", "baseline", "fold"}
)
_QUESTION_RATIO_WORDS = frozenset({"ratio", "ratios", "change"})
_RATIO_PHRASES = ("to baseline", "relative to", "% change", "percent change", "pct change")
# "req / s" is a rate, not a ratio: a slash followed by a time unit is an amount per time
_PER_TIME = re.compile(r"\s/\s*(s|sec|second|seconds|m|min|minute|h|hour|day|d|ms)\b")
_SPACED_SLASH = re.compile(r"\s/\s")
_TOKEN = re.compile(r"[a-z]+|×|%")
# units naming a dimensionless value: the value heuristic below applies only to these (or none),
# since 0.3 s, 1.2 s, 2.5 s are amounts that also straddle 1
_DIMENSIONLESS_UNITS = frozenset({"", "ratio", "x", "×", "1", "fold", "times"})


def ratio_suspicion(question: str, unit: str | None, table: PlotTable) -> str | None:
    """Why the values of linear (amount) bars look like ratios or changes against a baseline
    (telemetry-nerd-t304), or None. Drawn from zero, x0.5 and x2 look unequal and "no change" (1)
    is unmarked; the caller declares a ratio with scale="ratio". Signals: the unit or question
    names a ratio or a change (whole words, a spaced " / " that is no per-time rate, "%" with a
    negative value), or, for a dimensionless unit, every value in (0, 10) with values on both
    sides of 1."""
    u = (unit or "").strip().lower()
    q = question.lower()
    unit_words = set(_TOKEN.findall(u))
    if hit := sorted(unit_words & _UNIT_RATIO_WORDS):
        return f"the unit names a ratio or change ({hit[0]!r})"
    if hit := sorted(set(_TOKEN.findall(q)) & _QUESTION_RATIO_WORDS):
        return f"the question names a ratio or change ({hit[0]!r})"
    for text, where in ((u, "unit"), (q, "question")):
        if phrase := next((p for p in _RATIO_PHRASES if p in text), None):
            return f"the {where} names a change against a baseline ({phrase!r})"
        if _SPACED_SLASH.search(text) and not _PER_TIME.search(text):
            return f"the {where} is a quotient (' / ')"
    values = [v for c in table.columns for v in c.values if v is not None]
    if u in ("%", "percent") and any(v < 0 for v in values):
        return "the values are percentages with negatives (a % change, not a share)"
    if (
        u in _DIMENSIONLESS_UNITS
        and len(values) >= 2
        and all(0 < v < 10 for v in values)
        and any(v < 1 for v in values)
        and any(v > 1 for v in values)
    ):
        return "every value lies between 0 and 10, on both sides of 1"
    return None


def ratio_warning(why: str) -> str:
    """The plot_data warning for amount bars that look like ratios: names the form to use."""
    return (
        f"{RATIO_ON_ZERO_BASELINE}: {why}, but the bars are drawn as amounts from zero, where x0.5 "
        "and x2 look unequal and no change (1) is unmarked. If the values are ratios (a / b, "
        'now / baseline), draw again with scale="ratio" (log axis centred on 1); for % change '
        'pass 1 + pct/100 with scale="ratio". If they are amounts or shares of a whole, keep this.'
    )
