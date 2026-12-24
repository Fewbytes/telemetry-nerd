"""Arrow IPC files of a run directory and the data checks on output tables (spec §5.2).

Imports only polars (+ `fmt`); used by both the kernel (`tn.put`, lazily) and the daemon. No
pyarrow: the daemon runs without it (69ix.7); tier-2 code may still hand pyarrow/pandas data to
`tn`, which converts it to polars first.
"""

from __future__ import annotations

from collections.abc import Mapping
from pathlib import Path

import polars as pl

from telemetry_nerd.exchange import fmt
from telemetry_nerd.exchange.fmt import (
    DISTRIBUTION,
    TIME_SERIES,
    ExchangeError,
    check_columns,
    table_file,
    write_atomic,
)

_INT_BITS = {
    pl.Int8: "int8", pl.Int16: "int16", pl.Int32: "int32", pl.Int64: "int64", pl.Int128: "int128",
    pl.UInt8: "uint8", pl.UInt16: "uint16", pl.UInt32: "uint32", pl.UInt64: "uint64",
    pl.UInt128: "uint128",
}  # fmt: skip


def arrow_type_name(t: pl.DataType) -> str:
    """A polars dtype by its Arrow name, as pyarrow spells it (int64, double, string,
    timestamp[ms, tz=UTC], date32[day], decimal128(10, 2)): the names table metas store and
    the exchange contract (fmt.check_columns) reads, unchanged from when pyarrow made them."""
    base = t.base_type()
    if base in _INT_BITS:
        return _INT_BITS[base]
    if isinstance(t, pl.Datetime):
        return f"timestamp[{t.time_unit}{f', tz={t.time_zone}' if t.time_zone else ''}]"
    if isinstance(t, pl.Duration):
        return f"duration[{t.time_unit}]"
    if isinstance(t, pl.Decimal):
        return f"decimal128({t.precision}, {t.scale})"
    if isinstance(t, pl.List):
        return f"large_list<item: {arrow_type_name(t.inner)}>"
    names = {
        pl.Float16: "halffloat", pl.Float32: "float", pl.Float64: "double", pl.Boolean: "bool",
        pl.String: "string", pl.Binary: "binary", pl.Null: "null", pl.Date: "date32[day]",
        pl.Time: "time64[ns]", pl.Categorical: "dictionary<values=string>",
        pl.Enum: "dictionary<values=string>",
    }  # fmt: skip
    return names.get(base, str(t).lower())


def write_ipc(path: Path, table: pl.DataFrame) -> int:
    """Arrow IPC *file* format (random access, mmap-able), uncompressed; returns bytes written.
    Strings are written as Arrow string views (polars' own layout), so `read_ipc` maps them
    zero-copy (a large_string column is copied into views on every read: ~20 ms per 2M rows).
    pyarrow >= 16 and DuckDB read views; files written by pyarrow before 69ix.7 read as well."""
    write_atomic(path, lambda f: table.write_ipc(f, compression="uncompressed"))
    return path.stat().st_size


def write_tables(
    directory: Path, handle: str, tables: Mapping[str, pl.DataFrame]
) -> tuple[dict, int]:
    """Write each table as `fmt.table_file(handle, table)` in `directory`; returns the
    {table: file name} map and the total bytes written."""
    files, size = {}, 0
    for t, table in tables.items():
        files[t] = table_file(handle, t)
        size += write_ipc(directory / files[t], table)
    return files, size


def read_ipc(path: Path) -> pl.DataFrame:
    """Memory-mapped and zero-copy: the buffers point into the page cache. Files are only ever
    replaced by rename, so a mapped file is never truncated under a reader."""
    return pl.read_ipc(path, memory_map=True)


def column_types(table: pl.DataFrame) -> dict[str, str]:
    return {n: arrow_type_name(t) for n, t in table.schema.items()}


def _cast(table: pl.DataFrame, name: str, typ: pl.DataType) -> pl.DataFrame:
    col = table[name]
    if typ.is_integer() and col.dtype.is_float() and _nonintegral(col):
        raise ExchangeError(
            f"column {name!r} cannot be cast to {arrow_type_name(typ)}: it has fractions"
        )
    try:
        cast = col.cast(typ, strict=True)
    except (pl.exceptions.InvalidOperationError, pl.exceptions.ComputeError) as e:
        raise ExchangeError(f"column {name!r} cannot be cast to {arrow_type_name(typ)}: {e}") from e
    return table.with_columns(cast)


def _any(mask: pl.Series) -> bool:
    return bool(mask.any())


def _nonintegral(col: pl.Series) -> bool:
    """Any value with a fraction (NaN counts as one); integers never have."""
    if col.dtype.is_integer():
        return False
    valid = col.drop_nulls().cast(pl.Float64)
    return len(valid) > 0 and _any((valid != valid.floor()) | valid.is_nan())


def _gt(a: pl.Series, b: pl.Series, *, eq: bool = False) -> pl.Series:
    """a > b (a >= b with eq), false where either is NaN, as IEEE compares (polars orders NaN
    above every number)."""
    return (a >= b if eq else a > b) & ~a.is_nan() & ~b.is_nan()


def _series_key(meta: Mapping, table: pl.DataFrame) -> list[str]:
    if "series_id" in table.columns:
        return ["series_id"]
    return list(meta.get("labels") or [])


def duplicates(table: pl.DataFrame, keys: list[str], what: str) -> None:
    if table.height == 0:
        return
    if table.select(keys).is_duplicated().any():
        raise ExchangeError(f"duplicate rows for the same {' + '.join(keys)} in {what}")


def normalize_output(meta: Mapping, tables: Mapping[str, pl.DataFrame]) -> dict[str, pl.DataFrame]:
    """Check an output's tables against the column contract and the data rules; return them
    cast to canonical types. Raises ExchangeError with the reason."""
    rep = meta["representation"]
    expected = {"rows", "columns"} if rep == DISTRIBUTION else {"rows"}
    if "rows" not in tables or set(tables) - expected:
        raise ExchangeError(f"a {rep} output has tables {sorted(expected)}, got {sorted(tables)}")
    out: dict[str, pl.DataFrame] = {}
    for name, table in tables.items():
        if not isinstance(table, pl.DataFrame):
            raise ExchangeError(f"table {name!r} must be a polars DataFrame")
        check_columns(name, column_types(table), meta)
        for c in table.columns:
            if c in ("ts_ms", "count") and not (rep == DISTRIBUTION and c == "count"):
                table = _cast(table, c, pl.Int64)
            elif c == "series_id" or c in (meta.get("labels") or []):
                table = _cast(table, c, pl.String)
            else:
                table = _cast(table, c, pl.Float64)
        if table["ts_ms"].null_count():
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


def _check_time_series(meta: Mapping, rows: pl.DataFrame) -> None:
    avg = rows["avg"]
    if meta.get("uncertainty") is not None:
        lo, hi = rows["lo"], rows["hi"]
        missing = avg.is_not_null() & (lo.is_null() | hi.is_null())
        if _any(missing):
            n = int(missing.sum())
            raise ExchangeError(
                f"uncertainty is declared but lo/hi are null in {n} rows with a value; "
                "drop those rows or leave uncertainty out (tagged no_uncertainty)"
            )
        if _any(_gt(lo, hi)):
            raise ExchangeError("lo > hi in some rows: an interval must be [lo, hi]")
        if _any(lo.is_nan() | hi.is_nan()):
            raise ExchangeError("lo/hi contain NaN; use null for a missing bucket")
    if meta.get("exact") and _nonintegral(avg):
        raise ExchangeError(
            "exact=True is only for integral quantities such as counts; avg has fractions "
            "(declare an uncertainty instead)"
        )


def _check_distribution(meta: Mapping, rows: pl.DataFrame, columns: pl.DataFrame | None) -> None:
    for c in ("bucket_lo", "bucket_hi", "count"):
        if rows[c].null_count():
            raise ExchangeError(f"distribution rows: {c} has nulls")
    if _any(_gt(rows["bucket_lo"], rows["bucket_hi"], eq=True)):
        raise ExchangeError("distribution rows: bucket_lo must be < bucket_hi")
    count = rows["count"]
    if _any((count < 0) | count.is_nan()):
        raise ExchangeError("distribution rows: count must be >= 0")
    if meta.get("exact") and _nonintegral(count):
        raise ExchangeError("exact=True is only for integral counts; these counts have fractions")
    if columns is not None and columns["n"].null_count():
        raise ExchangeError("distribution columns: n has nulls")


# --- tables (bead p38i) ---------------------------------------------------------------------


def _plain_type(t: pl.DataType) -> bool:
    return (
        t.is_numeric() or t in (pl.Boolean, pl.String, pl.Date, pl.Null)
        or isinstance(t, pl.Datetime)
    )  # fmt: skip


def _numeric(t: pl.DataType) -> bool:
    return t.is_numeric()


def check_table(table: pl.DataFrame, what: str = "table") -> pl.DataFrame:
    """The shape every table dataset keeps: at most TABLE_MAX_ROWS rows, TABLE_MAX_COLUMNS
    columns and TABLE_MAX_BYTES decoded; unique, non-empty column names; plain column types
    (numbers, text, booleans, dates and times). Dictionary columns are decoded. Returns the
    table, ready to store. Raises ExchangeError opening with `over_limit` or `bad_table`."""
    if table.width == 0:
        raise ExchangeError(f"bad_table: {what} has no columns")
    if table.width > fmt.TABLE_MAX_COLUMNS:
        raise ExchangeError(
            f"over_limit: {what} has {table.width} columns, at most "
            f"{fmt.TABLE_MAX_COLUMNS}: select the columns the question needs first"
        )
    if table.height > fmt.TABLE_MAX_ROWS:
        raise ExchangeError(
            f"over_limit: {what} has {table.height} rows, at most {fmt.TABLE_MAX_ROWS}: "
            "filter or aggregate it first"
        )
    size = table.estimated_size()
    if size > fmt.TABLE_MAX_BYTES:
        raise ExchangeError(
            f"over_limit: {what} takes {size >> 20} MiB decoded, at most "
            f"{fmt.TABLE_MAX_BYTES >> 20} MiB: select fewer columns or rows first"
        )
    names = table.columns
    seen: set[str] = set()
    for n in names:
        if not n.strip() or len(n) > 128:
            raise ExchangeError(f"bad_table: {what} has a column name {n!r} (empty or > 128)")
        if n.lower() in seen:
            raise ExchangeError(f"bad_table: {what} has two columns named {n!r}")
        seen.add(n.lower())
    for name, t in table.schema.items():
        if isinstance(t, (pl.Categorical, pl.Enum)):
            table = table.with_columns(pl.col(name).cast(pl.String))
            t = pl.String()
        if not _plain_type(t):
            hint = (
                " (text that is not UTF-8? re-encode the file as UTF-8)" if t == pl.Binary else ""
            )
            raise ExchangeError(
                f"bad_table: column {name!r} of {what} has type {arrow_type_name(t)}; a table "
                f"keeps numbers, text, booleans, dates and times{hint}"
            )
    return table


def _col(table: pl.DataFrame, name: str, what: str, role: str) -> pl.Series:
    if name not in table.columns:
        raise ExchangeError(
            f"{what}: {role} column {name!r} is not a column (columns: "
            f"{', '.join(table.columns[:20])}{', ...' if table.width > 20 else ''})"
        )
    return table[name]


# an ISO-8601 text a time column may hold ends in its UTC offset: naive text is refused, never
# read in some assumed zone
_ZONED = r"(?:[Zz]|[+-]\d{2}(?::?\d{2})?)$"


def time_span(
    table: pl.DataFrame, column: str, what: str = "table"
) -> tuple[pl.DataFrame, int, int]:
    """Check `column` as a time column: a timestamp or date, epoch milliseconds (integers) or
    ISO-8601 text (parsed, the column replaced by the timestamps). Returns the table and the
    column's (min, max) in epoch milliseconds. Raises ExchangeError `bad_time_column`."""
    try:
        col = _col(table, column, what, "time")
    except ExchangeError as e:
        raise ExchangeError(f"bad_time_column: {e}") from e
    t = col.dtype
    if t == pl.String:
        naive = col.drop_nulls().filter(~col.drop_nulls().str.contains(_ZONED))
        try:
            if len(naive):
                raise ValueError(f"{naive[0]!r} has no timezone")
            parsed = col.str.to_datetime(time_unit="ms", time_zone="UTC", strict=True)
        except (ValueError, pl.exceptions.PolarsError) as e:
            raise ExchangeError(
                f"bad_time_column: {column!r} is text that is not ISO-8601 with a timezone "
                f"({str(e).splitlines()[0]}); convert it in run_code, or import without time_column"
            ) from e
        table = table.with_columns(parsed)
        col = parsed
    elif t == pl.Date:
        col = col.cast(pl.Datetime("ms", "UTC"))
    elif isinstance(t, pl.Datetime):
        col = col.dt.cast_time_unit("ms")
        if t.time_zone is None:
            col = col.dt.replace_time_zone("UTC")
    elif not t.is_integer():
        raise ExchangeError(
            f"bad_time_column: {column!r} has type {arrow_type_name(t)}; a time column holds "
            "timestamps, dates, epoch milliseconds or ISO-8601 text"
        )
    ms = col if col.dtype.is_integer() else col.dt.epoch("ms")
    if ms.null_count() == len(ms):
        raise ExchangeError(f"bad_time_column: {column!r} has no values")
    return table, int(ms.min()), int(ms.max())  # type: ignore[arg-type]


def check_table_output(meta: Mapping, table: pl.DataFrame) -> pl.DataFrame:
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
            if not _numeric(a.dtype):
                raise ExchangeError(
                    f"{what}: interval column {c!r} has type {arrow_type_name(a.dtype)}, not a number"
                )
        v, lo, hi = (cols[c].cast(pl.Float64) for c in (col, lo_c, hi_c))
        if _any(v.is_not_null() & (lo.is_null() | hi.is_null())):
            raise ExchangeError(
                f"{what}: {col!r} has a value without {lo_c!r}/{hi_c!r} in some rows"
            )
        if _any(lo.is_nan() | hi.is_nan()):
            raise ExchangeError(f"{what}: {lo_c!r}/{hi_c!r} contain NaN; use null")
        if _any(_gt(lo, hi)):
            raise ExchangeError(
                f"{what}: {lo_c!r} > {hi_c!r} in some rows: an interval is [lo, hi]"
            )
    for col in meta["exact"]:
        a = _col(table, col, what, "exact")
        if not _numeric(a.dtype) or (not a.dtype.is_integer() and _nonintegral(a)):
            raise ExchangeError(
                f"{what}: exact column {col!r} must hold integral counts "
                f"({arrow_type_name(a.dtype)}); declare an interval for an estimate instead"
            )
    if meta.get("time_column"):
        table, _, _ = time_span(table, meta["time_column"], what)
    return table
