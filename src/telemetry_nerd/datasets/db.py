"""DuckDB holds series data. Only the server process opens the file (single writer)."""

from __future__ import annotations

import functools
import random
import threading
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Concatenate, Protocol

import duckdb
import polars as pl

from telemetry_nerd.model.series import conform

_SCHEMA = [
    "CREATE TABLE IF NOT EXISTS series (series_id VARCHAR PRIMARY KEY, labels VARCHAR NOT NULL)",
    """CREATE TABLE IF NOT EXISTS cache_chunks (
        qkey VARCHAR, chunk_start BIGINT, fetched_at BIGINT, immutable BOOLEAN,
        PRIMARY KEY (qkey, chunk_start))""",
    """CREATE TABLE IF NOT EXISTS cache_buckets (
        qkey VARCHAR, chunk_start BIGINT, ts_ms BIGINT, series_id VARCHAR,
        avg DOUBLE, min DOUBLE, max DOUBLE, count BIGINT)""",
    "ALTER TABLE cache_chunks ADD COLUMN IF NOT EXISTS partial BIGINT DEFAULT 0",
    # a partial chunk's unknown spans and a chunk's informational source notes, as JSON (3o0);
    # NULL on chunks stored before these columns existed (read as: complete, no notes)
    "ALTER TABLE cache_chunks ADD COLUMN IF NOT EXISTS failed VARCHAR",
    "ALTER TABLE cache_chunks ADD COLUMN IF NOT EXISTS notes VARCHAR",
    # instant up to which a complete answer made the stored rows authoritative (fetch time minus
    # the settle window); NULL for partial chunks and for chunks stored before this column
    "ALTER TABLE cache_chunks ADD COLUMN IF NOT EXISTS covered_to BIGINT",
    # series ids a staleness marker ended inside the chunk, as JSON; NULL = could not tell
    "ALTER TABLE cache_chunks ADD COLUMN IF NOT EXISTS stale_ended VARCHAR",
    # (series id, ts_ms) buckets that held a counter reset, as JSON; NULL = could not tell
    "ALTER TABLE cache_chunks ADD COLUMN IF NOT EXISTS reset_cells VARCHAR",
    "CREATE TABLE IF NOT EXISTS datasets (id VARCHAR PRIMARY KEY, meta VARCHAR NOT NULL)",
    """CREATE TABLE IF NOT EXISTS dataset_rows (
        dataset_id VARCHAR, ts_ms BIGINT, series_id VARCHAR,
        avg DOUBLE, min DOUBLE, max DOUBLE, count BIGINT)""",
    """CREATE TABLE IF NOT EXISTS dist_rows (
        dataset_id VARCHAR, ts_ms BIGINT, series_id VARCHAR,
        bucket_lo DOUBLE, bucket_hi DOUBLE, count DOUBLE)""",
    """CREATE TABLE IF NOT EXISTS dist_columns (
        dataset_id VARCHAR, ts_ms BIGINT, series_id VARCHAR, n DOUBLE)""",
    # values of a windowless sample dataset (representation "samples"): no time axis, one
    # row per supplied value; value NULL = a missing value the caller supplied as null
    """CREATE TABLE IF NOT EXISTS sample_values (
        dataset_id VARCHAR, column_ix INTEGER, label VARCHAR, value DOUBLE)""",
    # a matrix row's caller-supplied name, repeated on every value of that row; NULL when unnamed
    "ALTER TABLE sample_values ADD COLUMN IF NOT EXISTS row_label VARCHAR",
    # a value's position within its column: reads order by (column_ix, row_ix), never by whatever
    # order the engine happens to return. Rows written before this column existed get their
    # position from rowid (insertion order; a dataset is inserted whole, in one transaction).
    "ALTER TABLE sample_values ADD COLUMN IF NOT EXISTS row_ix INTEGER",
    """UPDATE sample_values SET row_ix = o.n FROM (
        SELECT rowid AS rid, row_number() OVER (
            PARTITION BY dataset_id, column_ix ORDER BY rowid) - 1 AS n
        FROM sample_values WHERE row_ix IS NULL) o
       WHERE sample_values.rowid = o.rid""",
    # declared uncertainty of a value (e.g. a code output's CI); NULL when none was declared
    "ALTER TABLE dataset_rows ADD COLUMN IF NOT EXISTS lo DOUBLE",
    "ALTER TABLE dataset_rows ADD COLUMN IF NOT EXISTS hi DOUBLE",
    # evidence statistics tier-1 ops emitted (spec §5.4): a finding citing one without its
    # `source` gets it back from here; source '' = the op attributes no variation (a level)
    """CREATE TABLE IF NOT EXISTS op_statistics (
        dataset VARCHAR, name VARCHAR, method VARCHAR, value DOUBLE, source VARCHAR,
        PRIMARY KEY (dataset, name, method, value, source))""",
    # how the op stated the statistic, so a finding resting on its panel can be shown it as a
    # copyable citation (hk2r): interval bounds (NULL = unknown), exact, and its params as JSON
    "ALTER TABLE op_statistics ADD COLUMN IF NOT EXISTS lo DOUBLE",
    "ALTER TABLE op_statistics ADD COLUMN IF NOT EXISTS hi DOUBLE",
    "ALTER TABLE op_statistics ADD COLUMN IF NOT EXISTS exact BOOLEAN",
    "ALTER TABLE op_statistics ADD COLUMN IF NOT EXISTS params VARCHAR",
    # facts about the store itself: `token` names the caches of its datasets outside it (the
    # compute input exports), so a new store on an old data dir never reads a stale export
    "CREATE TABLE IF NOT EXISTS store_facts (key VARCHAR PRIMARY KEY, value VARCHAR NOT NULL)",
]


# One DuckDB connection per thread, never one shared across threads (with or without a lock):
# sync MCP tools run on worker threads while the HTTP API reads on the event loop. Each thread gets
# its own `con.cursor()` -- a separate connection to the same database, as DuckDB's multithreading
# guide recommends -- so transactions, registered views and pending results stay on the thread
# that made them, and readers never wait for writers (MVCC). Two writers that touch the same rows
# conflict instead of waiting: `write` retries the whole write on that conflict (kpa9, jesb).
class ThreadConnections:
    """Hands each thread its own cursor on `root` (created on first use, closed when the thread's
    locals are collected)."""

    def __init__(self, root: duckdb.DuckDBPyConnection) -> None:
        self._root = root
        self._local = threading.local()

    def get(self) -> duckdb.DuckDBPyConnection:
        con: duckdb.DuckDBPyConnection | None = getattr(self._local, "con", None)
        if con is None:
            con = self._local.con = self._root.cursor()
        return con


class _HasConnection(Protocol):
    @property
    def _con(self) -> duckdb.DuckDBPyConnection: ...


CONFLICT_RETRIES = 8


@contextmanager
def transaction(con: duckdb.DuckDBPyConnection) -> Iterator[duckdb.DuckDBPyConnection]:
    """One transaction on `con`: committed when the block ends, rolled back if it raises."""
    con.begin()
    try:
        yield con
    except BaseException:
        try:
            con.rollback()
        except duckdb.TransactionException:
            pass  # a failed statement or commit already ended the transaction
        raise
    con.commit()  # a conflict here raises TransactionException; DuckDB has rolled back


def write[S: _HasConnection, **P, R](
    method: Callable[Concatenate[S, P], R],
) -> Callable[Concatenate[S, P], R]:
    """Retry a method that writes when its transaction conflicts with another thread's (two
    cursors inserting the same key, or deleting the same row). The method must be safe to run
    again from the start: everything it wrote was rolled back."""

    @functools.wraps(method)
    def wrapper(self: S, *args: P.args, **kwargs: P.kwargs) -> R:
        for attempt in range(CONFLICT_RETRIES):
            try:
                return method(self, *args, **kwargs)
            except duckdb.TransactionException:
                if attempt == CONFLICT_RETRIES - 1:
                    raise
                time.sleep(0.005 * 2**attempt * (0.5 + random.random()))
        raise AssertionError("unreachable")

    return wrapper


def open_duckdb(path: str | Path) -> duckdb.DuckDBPyConnection:
    con = duckdb.connect(str(path))
    # one transaction: each autocommitted DDL statement wrote and synced on its own (~2.5x the
    # bytes and the time of a fresh database's setup)
    con.execute("BEGIN")
    try:
        for statement in _SCHEMA:
            con.execute(statement)
        con.execute("COMMIT")
    except BaseException:
        con.execute("ROLLBACK")
        raise
    return con


class _Stream:
    """A polars frame seen only through the Arrow PyCapsule stream interface. DuckDB reads a
    `pl.DataFrame` itself through pyarrow (`.to_arrow()`); an object that only exposes
    `__arrow_c_stream__` it scans directly, so the daemon needs no pyarrow (69ix.7)."""

    __slots__ = ("_df",)

    def __init__(self, df: pl.DataFrame) -> None:
        self._df = df

    def __arrow_c_stream__(self, requested_schema: object = None) -> object:
        return self._df.__arrow_c_stream__(requested_schema)


def arrow_stream(df: pl.DataFrame) -> _Stream:
    """What to hand `con.register` (or a replacement scan) for `df`: DuckDB scans it zero-copy
    over the Arrow C stream, never through pyarrow."""
    return _Stream(df)


def frame(rel: duckdb.DuckDBPyRelation) -> pl.DataFrame:
    """A relation's rows as a polars frame, over the Arrow C stream (no pyarrow). Rechunked: DuckDB
    streams a batch per ~120k rows, and contiguous columns are what numpy views and polars
    kernels want (`pl.from_arrow` rechunked the same way when this went through pyarrow)."""
    return pl.DataFrame(rel).rechunk()


def upsert_series(con: duckdb.DuckDBPyConnection, series: pl.DataFrame) -> None:
    con.register("_tn_series", arrow_stream(series))
    try:
        con.execute("INSERT OR IGNORE INTO series SELECT series_id, labels FROM _tn_series")
    finally:
        con.unregister("_tn_series")


def fetch_frame(
    con: duckdb.DuckDBPyConnection, sql: str, params: dict, schema: pl.Schema
) -> pl.DataFrame:
    # a relation, not a DB-API result: on duckdb 2.x arrow output from `execute()` copies the
    # rows once more (and warns). 2.x also refuses a relation while an earlier `execute()` on
    # this connection is unfinished (a `fetchone()` reads one row and leaves the rest pending):
    # `complete()` runs that one to its end first, and does nothing when none is pending.
    con.complete()
    return conform(frame(con.sql(sql, params=params)), schema)
