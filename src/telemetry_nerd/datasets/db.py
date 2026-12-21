"""DuckDB holds series data. Only the server process opens the file (single writer)."""

from __future__ import annotations

import functools
import threading
import weakref
from collections.abc import Callable
from pathlib import Path
from typing import Concatenate, Protocol

import duckdb
import pyarrow as pa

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
]


# One re-entrant lock per connection, shared by every store that holds it (DatasetStore,
# SeriesCache): sync MCP tools run on worker threads while the HTTP API reads on the event loop,
# all through the daemon's one connection. DuckDB 2.x refuses a second concurrent call ("connection
# is busy with another call"), and on any version a statement from another thread lands inside an
# open transaction or clobbers a pending result. Holding the lock for a whole store call makes a
# second caller wait instead (kpa9).
_locks: weakref.WeakKeyDictionary[duckdb.DuckDBPyConnection, threading.RLock] = (
    weakref.WeakKeyDictionary()
)
_locks_guard = threading.Lock()


def connection_lock(con: duckdb.DuckDBPyConnection) -> threading.RLock:
    """The lock every user of `con` holds for the whole of one call (statements, transaction and
    reading the result). Never hold it across an await."""
    with _locks_guard:
        lock = _locks.get(con)
        if lock is None:
            lock = _locks[con] = threading.RLock()
        return lock


class _HasConnection(Protocol):
    _con: duckdb.DuckDBPyConnection


def serialised[S: _HasConnection, **P, R](
    method: Callable[Concatenate[S, P], R],
) -> Callable[Concatenate[S, P], R]:
    """Run a method of an object holding `_con` under that connection's lock."""

    @functools.wraps(method)
    def wrapper(self: S, *args: P.args, **kwargs: P.kwargs) -> R:
        with connection_lock(self._con):
            return method(self, *args, **kwargs)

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


def upsert_series(con: duckdb.DuckDBPyConnection, series: pa.Table) -> None:
    con.register("_tn_series", series)
    try:
        con.execute("INSERT OR IGNORE INTO series SELECT series_id, labels FROM _tn_series")
    finally:
        con.unregister("_tn_series")


def fetch_arrow(
    con: duckdb.DuckDBPyConnection, sql: str, params: dict, schema: pa.Schema
) -> pa.Table:
    return con.execute(sql, params).to_arrow_table().cast(schema)
