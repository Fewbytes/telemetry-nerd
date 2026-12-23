"""Arrow IPC files of a run directory and the data checks on output tables (spec §5.2).

Imports only pyarrow (+ `fmt`); used by both the kernel (`tn.put`, lazily) and the daemon.
"""

from __future__ import annotations

from collections.abc import Mapping
from pathlib import Path

import pyarrow as pa
import pyarrow.compute as pc

from telemetry_nerd.exchange import fmt
from telemetry_nerd.exchange.fmt import (
    DISTRIBUTION,
    TIME_SERIES,
    ExchangeError,
    check_columns,
    table_file,
    write_atomic,
)


def write_ipc(path: Path, table: pa.Table) -> int:
    """Arrow IPC *file* format (random access, mmap-able), uncompressed; returns bytes written."""

    def _write(f) -> None:
        with pa.ipc.new_file(f, table.schema) as w:
            w.write_table(table)

    write_atomic(path, _write)
    return path.stat().st_size


def write_tables(directory: Path, handle: str, tables: Mapping[str, pa.Table]) -> tuple[dict, int]:
    """Write each table as `fmt.table_file(handle, table)` in `directory`; returns the
    {table: file name} map and the total bytes written."""
    files, size = {}, 0
    for t, table in tables.items():
        files[t] = table_file(handle, t)
        size += write_ipc(directory / files[t], table)
    return files, size


def read_ipc(path: Path) -> pa.Table:
    """Memory-mapped and zero-copy: the buffers point into the page cache. Files are only ever
    replaced by rename, so a mapped file is never truncated under a reader."""
    return pa.ipc.open_file(pa.memory_map(str(path), "r")).read_all()


def column_types(table: pa.Table) -> dict[str, str]:
    return {f.name: str(f.type) for f in table.schema}


def _cast(table: pa.Table, name: str, typ: pa.DataType) -> pa.Table:
    i = table.schema.get_field_index(name)
    try:
        col = table.column(i).cast(typ)
    except (pa.ArrowInvalid, pa.ArrowNotImplementedError) as e:
        raise ExchangeError(f"column {name!r} cannot be cast to {typ}: {e}") from e
    return table.set_column(i, pa.field(name, typ), col)


def _any(mask: pa.ChunkedArray | pa.Array) -> bool:
    return bool(pc.any(mask).as_py() or False)


def _nonintegral(col) -> bool:
    valid = pc.drop_null(col)
    return len(valid) > 0 and _any(pc.not_equal(valid, pc.floor(valid)))


def _series_key(meta: Mapping, table: pa.Table) -> list[str]:
    if "series_id" in table.column_names:
        return ["series_id"]
    return list(meta.get("labels") or [])


def duplicates(table: pa.Table, keys: list[str], what: str) -> None:
    if table.num_rows == 0:
        return
    counts = table.group_by(keys).aggregate([([], "count_all")])
    if pc.max(counts.column("count_all")).as_py() > 1:
        raise ExchangeError(f"duplicate rows for the same {' + '.join(keys)} in {what}")


def normalize_output(meta: Mapping, tables: Mapping[str, pa.Table]) -> dict[str, pa.Table]:
    """Check an output's tables against the column contract and the data rules; return them
    cast to canonical types. Raises ExchangeError with the reason."""
    rep = meta["representation"]
    expected = {"rows", "columns"} if rep == DISTRIBUTION else {"rows"}
    if "rows" not in tables or set(tables) - expected:
        raise ExchangeError(f"a {rep} output has tables {sorted(expected)}, got {sorted(tables)}")
    out: dict[str, pa.Table] = {}
    for name, table in tables.items():
        if not isinstance(table, pa.Table):
            raise ExchangeError(f"table {name!r} must be a pyarrow Table")
        check_columns(name, column_types(table), meta)
        for c in table.column_names:
            if c in ("ts_ms", "count") and not (rep == DISTRIBUTION and c == "count"):
                table = _cast(table, c, pa.int64())
            elif c == "series_id" or c in (meta.get("labels") or []):
                table = _cast(table, c, pa.string())
            else:
                table = _cast(table, c, pa.float64())
        if table.column("ts_ms").null_count:
            raise ExchangeError(f"{name}: ts_ms has nulls")
        bucket = ["bucket_lo"] if rep == DISTRIBUTION and name == "rows" else []
        duplicates(table, [*_series_key(meta, table), "ts_ms", *bucket], name)
        out[name] = table
    rows = out["rows"]
    if rep in TIME_SERIES:
        _check_time_series(meta, rows)
    else:
        _check_distribution(meta, rows, out.get("columns"))
    return out


def _check_time_series(meta: Mapping, rows: pa.Table) -> None:
    avg = rows.column("avg")
    if meta.get("uncertainty") is not None:
        has = pc.is_valid(avg)
        lo, hi = rows.column("lo"), rows.column("hi")
        missing = pc.and_(has, pc.or_(pc.is_null(lo), pc.is_null(hi)))
        if _any(missing):
            n = pc.sum(missing.cast(pa.int64())).as_py()
            raise ExchangeError(
                f"uncertainty is declared but lo/hi are null in {n} rows with a value; "
                "drop those rows or leave uncertainty out (tagged no_uncertainty)"
            )
        if _any(pc.greater(lo, hi)):
            raise ExchangeError("lo > hi in some rows: an interval must be [lo, hi]")
        if _any(pc.or_(pc.is_nan(lo), pc.is_nan(hi))):
            raise ExchangeError("lo/hi contain NaN; use null for a missing bucket")
    if meta.get("exact") and _nonintegral(avg):
        raise ExchangeError(
            "exact=True is only for integral quantities such as counts; avg has fractions "
            "(declare an uncertainty instead)"
        )


def _check_distribution(meta: Mapping, rows: pa.Table, columns: pa.Table | None) -> None:
    for c in ("bucket_lo", "bucket_hi", "count"):
        if rows.column(c).null_count:
            raise ExchangeError(f"distribution rows: {c} has nulls")
    if _any(pc.greater_equal(rows.column("bucket_lo"), rows.column("bucket_hi"))):
        raise ExchangeError("distribution rows: bucket_lo must be < bucket_hi")
    count = rows.column("count")
    if _any(pc.or_(pc.less(count, 0), pc.is_nan(count))):
        raise ExchangeError("distribution rows: count must be >= 0")
    if meta.get("exact") and _nonintegral(count):
        raise ExchangeError("exact=True is only for integral counts; these counts have fractions")
    if columns is not None and columns.column("n").null_count:
        raise ExchangeError("distribution columns: n has nulls")


# --- tables (bead p38i) ---------------------------------------------------------------------


def _plain_type(t: pa.DataType) -> bool:
    return (
        pa.types.is_integer(t) or pa.types.is_floating(t) or pa.types.is_boolean(t)
        or pa.types.is_string(t) or pa.types.is_large_string(t) or pa.types.is_string_view(t)
        or pa.types.is_timestamp(t) or pa.types.is_date(t) or pa.types.is_null(t)
        or pa.types.is_decimal(t)
    )  # fmt: skip


def _numeric(t: pa.DataType) -> bool:
    return pa.types.is_integer(t) or pa.types.is_floating(t) or pa.types.is_decimal(t)


def check_table(table: pa.Table, what: str = "table") -> pa.Table:
    """The shape every table dataset keeps: at most TABLE_MAX_ROWS rows, TABLE_MAX_COLUMNS
    columns and TABLE_MAX_BYTES decoded; unique, non-empty column names; plain column types
    (numbers, text, booleans, dates and times). Dictionary columns are decoded. Returns the
    table, ready to store. Raises ExchangeError opening with `over_limit` or `bad_table`."""
    if table.num_columns == 0:
        raise ExchangeError(f"bad_table: {what} has no columns")
    if table.num_columns > fmt.TABLE_MAX_COLUMNS:
        raise ExchangeError(
            f"over_limit: {what} has {table.num_columns} columns, at most "
            f"{fmt.TABLE_MAX_COLUMNS}: select the columns the question needs first"
        )
    if table.num_rows > fmt.TABLE_MAX_ROWS:
        raise ExchangeError(
            f"over_limit: {what} has {table.num_rows} rows, at most {fmt.TABLE_MAX_ROWS}: "
            "filter or aggregate it first"
        )
    if table.nbytes > fmt.TABLE_MAX_BYTES:
        raise ExchangeError(
            f"over_limit: {what} takes {table.nbytes >> 20} MiB decoded, at most "
            f"{fmt.TABLE_MAX_BYTES >> 20} MiB: select fewer columns or rows first"
        )
    names = table.column_names
    seen: set[str] = set()
    for n in names:
        if not n.strip() or len(n) > 128:
            raise ExchangeError(f"bad_table: {what} has a column name {n!r} (empty or > 128)")
        if n.lower() in seen:
            raise ExchangeError(f"bad_table: {what} has two columns named {n!r}")
        seen.add(n.lower())
    for i, f in enumerate(table.schema):
        t = f.type
        if pa.types.is_dictionary(t):
            table = table.set_column(
                i, pa.field(f.name, t.value_type), table.column(i).cast(t.value_type)
            )
            t = t.value_type
        if not _plain_type(t):
            hint = (
                " (text that is not UTF-8? re-encode the file as UTF-8)"
                if (pa.types.is_binary(t) or pa.types.is_large_binary(t))
                else ""
            )
            raise ExchangeError(
                f"bad_table: column {f.name!r} of {what} has type {t}; a table keeps numbers, "
                f"text, booleans, dates and times{hint}"
            )
    return table


def _col(table: pa.Table, name: str, what: str, role: str) -> pa.ChunkedArray:
    if name not in table.column_names:
        raise ExchangeError(
            f"{what}: {role} column {name!r} is not a column (columns: "
            f"{', '.join(table.column_names[:20])}{', ...' if table.num_columns > 20 else ''})"
        )
    return table.column(name)


def time_span(table: pa.Table, column: str, what: str = "table") -> tuple[pa.Table, int, int]:
    """Check `column` as a time column: a timestamp or date, epoch milliseconds (integers) or
    ISO-8601 text (parsed, the column replaced by the timestamps). Returns the table and the
    column's (min, max) in epoch milliseconds. Raises ExchangeError `bad_time_column`."""
    try:
        col = _col(table, column, what, "time")
    except ExchangeError as e:
        raise ExchangeError(f"bad_time_column: {e}") from e
    t = col.type
    if pa.types.is_string(t) or pa.types.is_large_string(t) or pa.types.is_string_view(t):
        try:
            parsed = pc.cast(col, pa.timestamp("ms", tz="UTC"))
        except (pa.ArrowInvalid, pa.ArrowNotImplementedError) as e:
            raise ExchangeError(
                f"bad_time_column: {column!r} is text that is not ISO-8601 with a timezone "
                f"({e}); convert it in run_code, or import without time_column"
            ) from e
        table = table.set_column(
            table.schema.get_field_index(column), pa.field(column, parsed.type), parsed
        )
        col = parsed
    elif pa.types.is_date(t) or pa.types.is_timestamp(t):
        col = pc.cast(col, pa.timestamp("ms", tz=getattr(t, "tz", None) or "UTC"))
    elif not pa.types.is_integer(t):
        raise ExchangeError(
            f"bad_time_column: {column!r} has type {t}; a time column holds timestamps, dates, "
            "epoch milliseconds or ISO-8601 text"
        )
    ms = pc.cast(col, pa.int64()) if not pa.types.is_integer(col.type) else col
    if ms.null_count == len(ms):
        raise ExchangeError(f"bad_time_column: {column!r} has no values")
    return table, int(pc.min(ms).as_py()), int(pc.max(ms).as_py())


def check_table_output(meta: Mapping, table: pa.Table) -> pa.Table:
    """A tn.put_table output against its meta (fmt.normalize_table_meta): the key identifies
    each row once; interval columns are numbers with lo <= hi, and a value has both bounds;
    exact columns hold integers; the time column reads as time."""
    name = meta.get("name") or "output"
    what = f"put_table {name!r}"
    table = check_table(table, what)
    if meta["key"]:
        for k in meta["key"]:
            _col(table, k, what, "key")
        duplicates(table, list(meta["key"]), what)
    for col, (lo_c, hi_c) in meta["intervals"].items():
        cols = {c: _col(table, c, what, r) for c, r in ((col, "value"), (lo_c, "lo"), (hi_c, "hi"))}
        for c, a in cols.items():
            if not _numeric(a.type):
                raise ExchangeError(
                    f"{what}: interval column {c!r} has type {a.type}, not a number"
                )
        v, lo, hi = (pc.cast(cols[c], pa.float64()) for c in (col, lo_c, hi_c))
        if _any(pc.and_(pc.is_valid(v), pc.or_(pc.is_null(lo), pc.is_null(hi)))):
            raise ExchangeError(
                f"{what}: {col!r} has a value without {lo_c!r}/{hi_c!r} in some rows"
            )
        if _any(pc.or_(pc.is_nan(lo), pc.is_nan(hi))):
            raise ExchangeError(f"{what}: {lo_c!r}/{hi_c!r} contain NaN; use null")
        if _any(pc.greater(lo, hi)):
            raise ExchangeError(
                f"{what}: {lo_c!r} > {hi_c!r} in some rows: an interval is [lo, hi]"
            )
    for col in meta["exact"]:
        a = _col(table, col, what, "exact")
        if not _numeric(a.type) or (not pa.types.is_integer(a.type) and _nonintegral(a)):
            raise ExchangeError(
                f"{what}: exact column {col!r} must hold integral counts ({a.type}); declare "
                "an interval for an estimate instead"
            )
    if meta.get("time_column"):
        table, _, _ = time_span(table, meta["time_column"], what)
    return table
