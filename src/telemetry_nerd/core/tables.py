"""Tables: an external file imported into the datastore, and the tables code puts back (p38i).

A table dataset (representation "table") holds any columns, with no series and no time grid:
ad hoc records that are not a telemetry source (a CSV export, a parquet file). It is evidence
about itself, never about a telemetry source: its `source` is `TABLE_SOURCE`, and so is the
source of every code output with a table anywhere in its lineage, telemetry inputs or not
(nc0n: `exchange.run._Ctx.source`), so a finding citing one is scoped to the table
(`scope_problem`), not to a source it does not measure, and cites no telemetry beside it.

* **Import** (`read_import`): one file, named by an absolute path on the daemon's machine, or CSV
  text. The path is resolved once, opened without following a link swapped in after resolving,
  must be a regular file of a known format (`FORMATS`) and at most `MAX_FILE_BYTES`; the bytes
  read are the bytes hashed and parsed, so the recorded sha256 is what was imported.
* **Citing** (`evidence_problem`): a statistic names a numeric column (`name`) and the row
  (`params.row`, {column: value}, matching exactly one row) and is cited as stored: the value,
  and the interval when the column has one, exact when it is an exact count, else
  uncertainty_unknown=true. Anything else is refused as fabrication.
"""

from __future__ import annotations

import hashlib
import io
import math
import os
import stat
from collections.abc import Mapping
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import polars as pl

from telemetry_nerd.datasets.store import (
    TABLE,
    TABLE_SOURCE,
    DatasetMeta,
    DatasetStore,
    cited_precision,
)
from telemetry_nerd.exchange import fmt
from telemetry_nerd.exchange.fmt import ExchangeError
from telemetry_nerd.exchange.tables import arrow_type_name, check_table, time_span
from telemetry_nerd.model.time import format_duration, iso

MAX_FILE_BYTES = 256 * 1024 * 1024
MAX_CSV_TEXT_BYTES = 5 * 1024 * 1024
#: file suffix -> (format, CSV delimiter)
FORMATS = {
    ".csv": ("csv", ","),
    ".tsv": ("csv", "\t"),
    ".parquet": ("parquet", None),
    ".pq": ("parquet", None),
}
DELIMITERS = {",": ",", ";": ";", "\t": "\t", "tab": "\t"}
#: rows of a code-output table listed in run_code's answer (a grouped aggregate to cite)
PREVIEW_ROWS = 20
#: columns listed in a summary; the rest are counted
SUMMARY_COLUMNS = 80
#: caveat: a naive timestamp column was read as UTC
NAIVE_TIME = "time_column_naive_utc"


class TableImportError(ValueError):
    """A refused import; the message opens with its code (bad_path, not_found, unreadable,
    unsupported_format, over_limit, bad_table, bad_time_column, bad_name)."""


@dataclass(frozen=True)
class ImportedTable:
    table: pl.DataFrame
    origin: dict
    start_ms: int = 0
    end_ms: int = 0
    caveats: list[str] = field(default_factory=list)


def _refuse(code: str, message: str) -> TableImportError:
    return TableImportError(f"{code}: {message}")


def _read_file(path: str) -> tuple[bytes, dict, str, str | None]:
    """The bytes of the one file `path` names, its origin and its (format, delimiter)."""
    if not isinstance(path, str) or not path.strip() or "\x00" in path:
        raise _refuse("bad_path", f"path {path!r} is not a file path")
    if not os.path.isabs(path):
        raise _refuse(
            "bad_path",
            f"{path!r} is relative; give an absolute path on the daemon's machine (a relative "
            "path would be read against the daemon's working directory)",
        )
    real = os.path.realpath(path)
    suffix = Path(real).suffix.lower()
    if suffix not in FORMATS:
        raise _refuse(
            "unsupported_format",
            f"{real!r} is not a {', '.join(FORMATS)} file (judged by the name of the file read)",
        )
    form, delimiter = FORMATS[suffix]
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    try:
        fd = os.open(real, flags | getattr(os, "O_CLOEXEC", 0))
    except FileNotFoundError as e:
        raise _refuse("not_found", f"no file at {real!r}") from e
    except IsADirectoryError as e:
        raise _refuse("bad_path", f"{real!r} is a directory, not a file") from e
    except OSError as e:  # permission, or a link swapped in after resolving (ELOOP)
        raise _refuse("unreadable", f"{real!r}: {e.strerror or e}") from e
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise _refuse("bad_path", f"{real!r} is not a regular file")
        if st.st_size > MAX_FILE_BYTES:
            raise _refuse(
                "over_limit",
                f"{real!r} is {st.st_size >> 20} MiB, at most {MAX_FILE_BYTES >> 20} MiB: "
                "export the columns and rows the question needs",
            )
        chunks, size = [], 0
        while chunk := os.read(fd, 1 << 20):
            size += len(chunk)
            if size > MAX_FILE_BYTES:
                raise _refuse("over_limit", f"{real!r} grew past {MAX_FILE_BYTES >> 20} MiB")
            chunks.append(chunk)
    finally:
        os.close(fd)
    data = b"".join(chunks)
    origin = {
        "kind": "file",
        "path": path,
        "resolved": real,
        "format": form,
        "bytes": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
        "mtime": iso(int(st.st_mtime * 1000)),
    }
    return data, origin, form, delimiter


# what pyarrow's CSV reader took for a missing value, so a file imports as it did before 69ix.7
_CSV_NULLS = [
    "", "#N/A", "#N/A N/A", "#NA", "-1.#IND", "-1.#QNAN", "-NaN", "-nan", "1.#IND", "1.#QNAN",
    "N/A", "NA", "NULL", "NaN", "n/a", "nan", "null",
]  # fmt: skip


def _parse(data: bytes, form: str, delimiter: str | None, what: str) -> pl.DataFrame:
    try:
        if form == "parquet":
            cols = len(pl.read_parquet_schema(io.BytesIO(data)))
            rows = pl.scan_parquet(io.BytesIO(data)).select(pl.len()).collect().item()
            if rows > fmt.TABLE_MAX_ROWS or cols > fmt.TABLE_MAX_COLUMNS:
                raise _refuse(
                    "over_limit",
                    f"{what} has {rows} rows x {cols} columns, at most {fmt.TABLE_MAX_ROWS} x "
                    f"{fmt.TABLE_MAX_COLUMNS}",
                )
            return pl.read_parquet(io.BytesIO(data))
        if data.startswith(b"\xef\xbb\xbf"):
            data = data[3:]
        sep = delimiter or ","
        # polars renames a repeated header ("a", "a_duplicated_0"): refuse it, as check_table
        # refuses two columns of one name
        header = pl.read_csv(
            io.BytesIO(data), separator=sep, has_header=False, n_rows=1, infer_schema=False
        ).row(0)
        seen: set = set()
        for n in header:
            if n in seen:
                raise _refuse("bad_table", f"{what} has two columns named {n!r}")
            seen.add(n)
        return pl.read_csv(
            io.BytesIO(data),
            separator=sep,
            try_parse_dates=True,
            infer_schema_length=None,
            null_values=_CSV_NULLS,
        )
    except (pl.exceptions.PolarsError, OSError) as e:
        hint = " (text that is not UTF-8? re-encode the file as UTF-8)" if "utf-8" in str(e) else ""
        raise _refuse("unreadable", f"{what} is not a readable {form} file: {e}{hint}") from e


def read_import(
    *,
    path: str | None = None,
    csv: str | None = None,
    time_column: str | None = None,
    delimiter: str | None = None,
) -> ImportedTable:
    """Read one table to import: the file at `path` or the CSV text `csv` (exactly one). Raises
    TableImportError naming the reason. Nothing but that one file is read."""
    if (path is None) == (csv is None):
        raise _refuse("bad_path", "pass exactly one of path or csv")
    if delimiter is not None and delimiter not in DELIMITERS:
        raise _refuse("bad_table", f"delimiter must be one of , ; tab, got {delimiter!r}")
    if csv is not None:
        data = csv.encode("utf-8")
        if len(data) > MAX_CSV_TEXT_BYTES:
            raise _refuse(
                "over_limit",
                f"CSV text is {len(data) >> 10} KiB, at most {MAX_CSV_TEXT_BYTES >> 20} MiB: "
                "write it to a file and import the path",
            )
        origin = {
            "kind": "csv_text",
            "format": "csv",
            "bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
        }
        form, sep, what = "csv", ",", "the CSV text"
    else:
        data, origin, form, sep = _read_file(path or "")
        what = origin["resolved"]
    if delimiter is not None:
        if form != "csv":
            raise _refuse("bad_table", "delimiter applies to CSV only")
        sep = DELIMITERS[delimiter]
    if sep != ",":
        origin["delimiter"] = sep
    try:
        table = check_table(_parse(data, form, sep, what), what)
    except ExchangeError as e:
        code, _, msg = str(e).partition(": ")
        raise _refuse(code if code in ("over_limit", "bad_table") else "bad_table", msg) from e
    caveats: list[str] = []
    start = end = 0
    if time_column is not None:
        t = table.schema.get(time_column)
        if isinstance(t, pl.Datetime) and t.time_zone is None:
            caveats.append(NAIVE_TIME)
        try:
            table, start, end = time_span(table, time_column, what)
        except ExchangeError as e:
            raise TableImportError(str(e)) from e
    return ImportedTable(table, origin, start, end, caveats)


# --- reading a stored table -------------------------------------------------------------------


def is_table_derived(meta: DatasetMeta) -> bool:
    """Whether `meta` is a table or computed with one (a table anywhere in its lineage, with
    telemetry or not): evidence about the table, not about a source."""
    return meta.source == TABLE_SOURCE


def scope_hint(meta: DatasetMeta) -> dict:
    """A finding scope for evidence from this table dataset (copy, and state the aggregation):
    the table, over its time column's range, else the instant it was stored."""
    if meta.end_ms > meta.start_ms or meta.start_ms:
        start = meta.start_ms // 1000 * 1000
        end = max(-(-meta.end_ms // 1000) * 1000, start + 1000)
    else:
        end = -(-meta.created_at_ms // 1000) * 1000
        start = end - 1000
    name = (meta.table or {}).get("name") or meta.expr
    return {
        "source": TABLE_SOURCE,
        "selector": name,
        "start": iso(start),
        "end": iso(end),
        "step": format_duration(end - start),
        "aggregation": "table",
    }


def _num(v: Any) -> Any:
    if isinstance(v, float):
        return v if not math.isfinite(v) or v == 0 else float(f"{v:.6g}")
    if isinstance(v, int | str | bool) or v is None:
        return v
    return str(v)


def summary(meta: DatasetMeta, rows: pl.DataFrame | None = None, preview: bool = False) -> dict:
    """What a tool answer says about a table dataset: never its bulk rows. `preview` lists up to
    PREVIEW_ROWS rows of a small table (a code output's grouped aggregate, to cite from)."""
    info = meta.table or {}
    cols = info.get("columns") or []
    out: dict = {
        "dataset": meta.id,
        "name": info.get("name"),
        "representation": TABLE,
        "rows": info.get("rows"),
        "columns": [f"{c['name']}: {c['type']}" for c in cols[:SUMMARY_COLUMNS]],
    }
    if len(cols) > SUMMARY_COLUMNS:
        out["more_columns"] = len(cols) - SUMMARY_COLUMNS
    for k in ("key", "intervals", "exact", "time_column", "origin"):
        if info.get(k):
            out[k] = info[k]
    if info.get("time_column"):
        out["time_range"] = [iso(meta.start_ms), iso(meta.end_ms)]
    if meta.uncertainty:
        out["uncertainty"] = meta.uncertainty
    if meta.source_caveats:
        out["caveats"] = list(meta.source_caveats)
    if preview and rows is not None and rows.height <= PREVIEW_ROWS:
        out["preview"] = [{k: _num(v) for k, v in r.items()} for r in rows.to_dicts()]
    out["cite"] = cite_hint(meta, rows)
    out["scope"] = scope_hint(meta)
    return out


def cite_hint(meta: DatasetMeta, rows: pl.DataFrame | None) -> dict:
    """A ready citation of one cell, as stored (first numeric column, first row)."""
    info = meta.table or {}
    intervals, exact = info.get("intervals") or {}, set(info.get("exact") or [])
    numeric = [
        c["name"] for c in info.get("columns") or []
        if c["type"].startswith(("int", "uint", "double", "float", "decimal", "halffloat"))
    ]  # fmt: skip
    pick = next((c for c in numeric if c in intervals), None) or next(
        (c for c in numeric if c in exact), numeric[0] if numeric else None
    )
    stat: dict = {"kind": "statistic", "dataset": meta.id, "name": pick or "<column>"}
    if rows is not None and rows.height and pick:
        first = rows.row(0, named=True)
        key = (
            info.get("key")
            or [c for c in rows.columns if c not in numeric and c != info.get("time_column")][:2]
        )
        stat["value"] = first[pick]
        if pick in intervals:
            lo, hi = intervals[pick]
            stat["interval"] = [first[lo], first[hi]]
        elif pick in exact:
            stat["exact"] = True
        else:
            stat["uncertainty_unknown"] = True
        stat["method"] = (meta.producer or {}).get("description") or "<how it was computed>"
        if rows.height > 1:
            stat["params"] = {"row": {k: _num(first[k]) for k in key}}
    return stat


def _cell_matches(cited: float, stored: float) -> bool:
    tol = cited_precision(cited) * (1 + 1e-9) + 1e-12 * abs(stored)
    return abs(cited - stored) <= tol


def evidence_problem(
    datasets: DatasetStore, meta: DatasetMeta, statistic: dict | None
) -> str | None:
    """Why citing table dataset `meta` would misstate it, or None (see the module docstring)."""
    if meta.representation != TABLE:
        return None
    info = meta.table or {}
    name = info.get("name") or meta.id
    if statistic is None:
        return f"{meta.id} is a table ({name!r}): cite a cell as a statistic, not a panel"
    _, rows = datasets.get_table(meta.id)
    col = statistic["name"]
    if col not in rows.columns:
        return f"{meta.id} ({name!r}) has no column {col!r}; name the column of the cited value"
    df = rows
    assert isinstance(df, pl.DataFrame)
    want = (statistic.get("params") or {}).get("row")
    if want is None:
        if df.height != 1:
            key = info.get("key") or []
            return (
                f"{meta.id} has {df.height} rows: name the cited one with params.row = "
                f"{{column: value}}" + (f" (key columns: {', '.join(key)})" if key else "")
            )
        hit = df
    else:
        if not isinstance(want, Mapping) or not want:
            return "params.row must be {column: value, ...} naming one row"
        hit = df
        try:
            for c, v in want.items():
                if c not in df.columns:
                    return f"params.row names {c!r}, not a column of {meta.id}"
                hit = hit.filter(pl.col(c).is_null() if v is None else pl.col(c) == v)
        except (pl.exceptions.PolarsError, TypeError) as e:
            return f"params.row {dict(want)} cannot be compared with {meta.id}'s columns: {e}"
        if hit.height != 1:
            return f"params.row {dict(want)} matches {hit.height} rows of {meta.id}, not one"
    row = hit.row(0, named=True)
    stored = row[col]
    if isinstance(stored, bool) or not isinstance(stored, int | float):
        return f"{col!r} of that row is {stored!r}, not a number"
    if not _cell_matches(float(statistic["value"]), float(stored)):
        return f"{col!r} of that row is {_num(stored)}: cite it as stored"
    intervals, exact = info.get("intervals") or {}, info.get("exact") or []
    cited_iv = statistic.get("interval")
    if col in intervals:
        lo, hi = (row[c] for c in intervals[col])
        if cited_iv is None or not (
            _cell_matches(float(cited_iv[0]), float(lo))
            and _cell_matches(float(cited_iv[1]), float(hi))
        ):
            return f"{col!r} of that row has interval [{_num(lo)}, {_num(hi)}]: cite it as stored"
    elif col in exact:
        if not statistic.get("exact"):
            return f"{col!r} is an exact count: cite it with exact=true"
    elif not statistic.get("uncertainty_unknown"):
        return (
            f"{col!r} of {meta.id} was stored with no interval and not as exact: cite it with "
            "uncertainty_unknown=true (or put an interval for it with tn.put_table)"
        )
    return None


def scope_problem(scope_source: str, metas: list[DatasetMeta]) -> str | None:
    """Imported data is evidence about itself (skills/plot-mode): a finding citing table data
    is scoped to the table (scope.source = TABLE_SOURCE), and one scoped to a table cites only
    table data."""
    tables = [m for m in metas if is_table_derived(m)]
    if tables and scope_source != TABLE_SOURCE:
        m = tables[0]
        return (
            f"imported_data_scope: {m.id} is (computed from) an imported table, evidence about "
            f"that table, not about source {scope_source!r}: give scope.source={TABLE_SOURCE!r} "
            f"and scope.selector the table name, e.g. {scope_hint(m)}"
        )
    if scope_source == TABLE_SOURCE and (other := [m.id for m in metas if not is_table_derived(m)]):
        return (
            f"imported_data_scope: scope.source={TABLE_SOURCE!r} is for evidence from imported "
            f"tables, but {', '.join(other)} come from a telemetry source: make two findings"
        )
    return None


def plot_columns(
    datasets: DatasetStore, dataset: str, columns: list[str], labels: str | None
) -> tuple[dict[str, list], list[str] | None, dict[str, list] | None]:
    """The columns of a table dataset to draw (plot_data(table=...)): {column: values}, the
    label column's values as bar names, and the declared intervals of the columns as whiskers."""
    meta, rows = datasets.get_table(dataset)
    info = meta.table or {}
    if not columns:
        raise ValueError("table.columns: name the numeric columns to draw")
    for c in [*columns, *([labels] if labels else [])]:
        if c not in rows.columns:
            raise ValueError(f"table {dataset} has no column {c!r}")
    data = {}
    for c in columns:
        t = rows.schema[c]
        if not t.is_numeric():
            raise ValueError(
                f"column {c!r} of {dataset} has type {arrow_type_name(t)}: only numbers are drawn"
            )
        data[c] = [None if v is None else float(v) for v in rows[c].to_list()]
    names = None
    if labels:
        names = ["" if v is None else str(v) for v in rows[labels].to_list()]
    whiskers = {}
    for c in columns:
        if c in (info.get("intervals") or {}):
            lo, hi = (rows[x].to_list() for x in info["intervals"][c])
            whiskers[c] = [
                None if v is None or a is None or b is None else [float(a), float(b)]
                for v, a, b in zip(data[c], lo, hi, strict=True)
            ]
    return data, names, whiskers or None
