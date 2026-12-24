"""Immutable datasets: a snapshot of buckets for (source, expr, range, step)."""

from __future__ import annotations

import json
import re
import secrets
from collections.abc import Callable, Mapping, Sequence
from dataclasses import asdict, dataclass, field

import duckdb
import polars as pl

from telemetry_nerd.analysis.mergekind import MergeKind, merge_kind
from telemetry_nerd.datasets.db import (
    ThreadConnections,
    arrow_stream,
    fetch_frame,
    frame,
    transaction,
    upsert_series,
    write,
)
from telemetry_nerd.exchange.tables import arrow_type_name
from telemetry_nerd.model.calendar import CalendarStep, calendar_slots, calendar_step_of_label
from telemetry_nerd.model.distribution import COLUMN_SCHEMA, DIST_SCHEMA, BucketScheme, DistResult
from telemetry_nerd.model.errors import NotFound
from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA, FetchResult
from telemetry_nerd.model.time import TimeRange, format_duration, now_ms

# the code node of data the caller supplied inline (core.inline_series): no source behind it
SUPPLIED_NODE = "inline"
#: representation of a tabular dataset: any columns, no series, no time grid (bead p38i)
TABLE = "table"
#: the `source` of an imported table and of everything computed from one alone: never the name
#: of a telemetry source, so nothing reads it as evidence about one
TABLE_SOURCE = "table"
_TABLE_ID = re.compile(r"^[A-Za-z0-9_-]{1,64}$")


def _table_name(dataset_id: str) -> str:
    """The DuckDB table holding a table dataset's rows (the id is checked: it is interpolated)."""
    if not _TABLE_ID.match(dataset_id):
        raise ValueError(f"not a dataset id: {dataset_id!r}")
    return f'"tbl_{dataset_id}"'


@dataclass(frozen=True)
class DatasetMeta:
    id: str
    source: str
    expr: str
    start_ms: int
    end_ms: int
    step_ms: int
    resolution_ms: int
    representation: str = "bucket_agg"
    created_at_ms: int = 0
    partial: int = 0  # incomplete source cells dropped while fetching
    quantile: float | None = None  # q of a quantile dataset
    n_min: int | None = None  # observations per bucket for a meaningful quantile
    scheme: dict | None = None  # bucket scheme of a distribution dataset
    histogram: dict | None = None  # {"selector", "by"}: the histogram a distribution came from
    source_caveats: list[str] = field(default_factory=list)  # conversion caveats from the source
    derived: dict | None = None  # filter() output: {op, from, label, reason, period_ms, ...}
    failed_spans: list[list] = field(default_factory=list)  # [[a, b, reason]] fetch failures
    # [member, start_ms, end_ms, reporting, total] spans an aggregate's members were silent in
    # (model.member_gaps.MemberGap.to_row); empty also when the companion query was not run
    member_gaps: list[list] = field(default_factory=list)
    # source semantics that shape how values read, recorded at query time (the dataset is a
    # snapshot; the source may be reconfigured): {"post_gap_increase_spike": True}
    semantics_flags: dict = field(default_factory=dict)
    # ids of series a staleness marker ended (FetchResult.stale_ended); None = not determinable
    stale_ended_series: list[str] | None = None
    # [series id, ts_ms] of buckets that held a counter reset (FetchResult.reset_cells)
    reset_cells: list[list] | None = None
    # Tier-2 code outputs (spec §5.2). Lineage: the producing code node and the input datasets.
    producer: dict | None = None  # {"kind": "code", "node", "output", "description"}
    parents: list[str] = field(default_factory=list)
    unit: str | None = None  # declared by the producer; None = look it up in the catalog
    # declared uncertainty: {"method", "level"} with lo/hi per row, or {"exact": True};
    # None = undeclared (a code output then carries the no_uncertainty caveat)
    uncertainty: dict | None = None
    fit: dict | None = None  # representation "estimate": {model, method, params, ...}
    #: the language `expr` is written in, so show, notes and analysis never re-parse an
    #: Elasticsearch expr as PromQL (even after the source is disconnected)
    query_language: str = "promql"
    #: the calendar cadence ("1mo", "1q", "1y") the buckets follow; None = fixed `step_ms`.
    #: `step_ms` then only widens each point: coverage is judged on the calendar slots
    calendar_step: str | None = None
    #: how `resolution_ms` was chosen for this query on a source whose jobs have different
    #: series intervals (core.series_interval; bead iui2); None: the source's, no choice made
    series_interval: dict | None = None
    #: representation "table" (an imported file or a code node's tn.put_table; bead p38i):
    #: {name, columns: [{name, type}], rows, key, intervals, exact, time_column, origin?}
    table: dict | None = None

    @property
    def calendar(self) -> CalendarStep | None:
        return None if self.calendar_step is None else calendar_step_of_label(self.calendar_step)

    @property
    def step_label(self) -> str:
        return self.calendar.label if self.calendar else format_duration(self.step_ms)

    @property
    def expected_buckets(self) -> int:
        """Buckets the range holds on this dataset's grid, a missing one included."""
        if self.calendar:
            return len(calendar_slots(self.start_ms, self.end_ms, self.calendar))
        return (self.end_ms - self.start_ms) // self.step_ms + 1

    @property
    def coverage_by_presence(self) -> bool:
        """Whether bucket_state judges a bucket by holding a value, not by its sample count: a
        quantile has no counts, a calendar step is no multiple of `step_ms`, and supplied data has
        no samples behind its values."""
        return self.representation == "quantile" or self.calendar_step is not None or self.supplied

    @property
    def supplied(self) -> bool:
        """Data the caller supplied (plot_data, plot_csv), or a filter of it: no source semantics,
        so its coverage is what the caller stated (n and missing per series), nothing more."""
        return self.code_node == SUPPLIED_NODE

    @property
    def slots(self) -> list[int]:
        """Bucket end times of the dataset's grid: calendar slots, else `step_ms` apart from
        `start_ms` (caller data is anchored at its first stamp, not at the epoch)."""
        if self.calendar:
            return calendar_slots(self.start_ms, self.end_ms, self.calendar)
        return list(range(self.start_ms, self.end_ms + 1, self.step_ms))

    def to_dict(self) -> dict:
        return asdict(self)

    @property
    def merge_kind(self) -> MergeKind:
        """How this dataset's buckets combine across time. Code outputs and non-PromQL sources
        have no expression to classify: they keep the sample mean (count-weighted)."""
        if self.representation == "quantile":
            return "quantile"
        if self.code_node is not None or self.query_language != "promql":
            return "sample_mean"
        return merge_kind(self.expr, self.step_ms, self.resolution_ms)

    @property
    def code_node(self) -> str | None:
        """The code node that produced this dataset (directly, or through a filter of a code
        output), or None for data fetched from a source. A code output is fixed data: its
        `expr` names the output, not a query, so nothing may re-fetch it from `source`."""
        if self.producer and self.producer.get("kind") == "code":
            return self.producer.get("node")
        return None


# the expression of a code output as stored (exchange: f"code:{node}/{name}"); never PromQL
CODE_EXPR = re.compile(r"^code:[A-Za-z0-9][A-Za-z0-9_-]{0,63}/[a-z][a-z0-9_]{0,63}$")


def is_code_expr(expr: str) -> bool:
    return bool(CODE_EXPR.match(expr.strip()))


@dataclass(frozen=True)
class Lineage:
    """Provenance and declared semantics of a derived dataset (tier-2 code outputs)."""

    producer: dict
    parents: tuple[str, ...] = ()
    unit: str | None = None
    uncertainty: dict | None = None
    fit: dict | None = None
    caveats: tuple[str, ...] = ()

    def fields(self) -> dict:
        return {
            "producer": dict(self.producer),
            "parents": list(self.parents),
            "unit": self.unit,
            "uncertainty": dict(self.uncertainty) if self.uncertainty else None,
            "fit": self.fit,
        }


def _union(*groups) -> list[str]:
    return list(dict.fromkeys(c for g in groups for c in g))


INTERVAL_SCHEMA = pl.Schema(
    {"ts_ms": pl.Int64, "series_id": pl.String, "lo": pl.Float64, "hi": pl.Float64}
)


class DatasetStore:
    def __init__(
        self,
        con: duckdb.DuckDBPyConnection,
        new_id: Callable[[str], str],
        clock: Callable[[], int] = now_ms,
    ) -> None:
        self._cons = ThreadConnections(con)
        self._new_id = new_id
        self._clock = clock
        #: called with the ids of deleted datasets (the compute input cache drops their exports)
        self.on_delete: list[Callable[[Sequence[str]], None]] = []

    @property
    def _con(self) -> duckdb.DuckDBPyConnection:
        """This thread's own connection (never shared across threads)."""
        return self._cons.get()

    @write
    def put(
        self,
        *,
        source: str,
        expr: str,
        rng: TimeRange,
        step_ms: int,
        resolution_ms: int,
        result: FetchResult,
        representation: str = "bucket_agg",
        quantile: float | None = None,
        n_min: int | None = None,
        histogram: dict | None = None,
        derived: dict | None = None,
        semantics_flags: dict | None = None,
        lineage: Lineage | None = None,
        caveats: Sequence[str] = (),
        query_language: str = "promql",
        member_gaps: Sequence[Sequence] = (),
        calendar: CalendarStep | None = None,
        series_interval: dict | None = None,
    ) -> DatasetMeta:
        meta = DatasetMeta(
            id=self._new_id("d"),
            source=source,
            expr=expr,
            start_ms=rng.start_ms,
            end_ms=rng.end_ms,
            step_ms=step_ms,
            resolution_ms=resolution_ms,
            created_at_ms=self._clock(),
            partial=result.partial,
            representation=representation,
            quantile=quantile,
            n_min=n_min,
            histogram=histogram,
            derived=derived,
            failed_spans=[list(f) for f in result.failed],
            member_gaps=[list(g) for g in member_gaps],
            semantics_flags=dict(semantics_flags or {}),
            stale_ended_series=None if result.stale_ended is None else list(result.stale_ended),
            reset_cells=None
            if result.reset_cells is None
            else [list(c) for c in result.reset_cells],
            query_language=query_language,
            calendar_step=None if calendar is None else calendar.label,
            series_interval=series_interval,
            source_caveats=_union(
                lineage.caveats if lineage else (),
                caveats,
                [f"source_warning:{n}" for n in result.notes],
            ),
            **(lineage.fields() if lineage else {}),
        )
        names = result.buckets.columns
        has_interval = "lo" in names and "hi" in names
        if has_interval != bool(meta.uncertainty and not meta.uncertainty.get("exact")):
            raise ValueError("lo/hi columns go with a declared interval uncertainty, and only then")
        cols = "ts_ms, series_id, avg, min, max, count" + (", lo, hi" if has_interval else "")
        with transaction(self._con) as con:
            self._insert_meta(meta)
            con.register("_tn_ds", arrow_stream(result.buckets))
            try:
                con.execute(
                    f"""INSERT INTO dataset_rows (dataset_id, {cols})
                        SELECT $id, {cols} FROM _tn_ds""",
                    {"id": meta.id},
                )
            finally:
                con.unregister("_tn_ds")
            upsert_series(con, result.series)
        return meta

    @write
    def token(self) -> str:
        """A random name of this store, made once and kept in it (store_facts.token)."""
        row = self._con.execute("SELECT value FROM store_facts WHERE key = 'token'").fetchone()
        if row is not None:
            return row[0]
        self._con.execute(
            "INSERT INTO store_facts VALUES ('token', $t) ON CONFLICT DO NOTHING",
            {"t": secrets.token_hex(6)},
        )
        return self._con.execute("SELECT value FROM store_facts WHERE key = 'token'").fetchone()[0]

    def _insert_meta(self, meta: DatasetMeta) -> None:
        self._con.execute(
            "INSERT INTO datasets VALUES ($id, $m)",
            {"id": meta.id, "m": json.dumps(meta.to_dict())},
        )

    def meta(self, dataset_id: str) -> DatasetMeta:
        row = self._con.execute(
            "SELECT meta FROM datasets WHERE id = $id", {"id": dataset_id}
        ).fetchone()
        if row is None:
            raise NotFound(f"dataset {dataset_id} not found")
        return DatasetMeta(**json.loads(row[0]))

    def list_metas(self) -> list[DatasetMeta]:
        rows = self._con.execute("SELECT meta FROM datasets").fetchall()
        return [DatasetMeta(**json.loads(r[0])) for r in rows]

    def exists(self, dataset_id: str) -> bool:
        return (
            self._con.execute(
                "SELECT 1 FROM datasets WHERE id = $id", {"id": dataset_id}
            ).fetchone()
            is not None
        )

    def lineage(self) -> dict[str, list[str]]:
        """Every dataset id -> its parents (the datasets a derived one was computed from)."""
        rows = self._con.execute("SELECT id, meta FROM datasets").fetchall()
        return {did: list(json.loads(meta).get("parents") or []) for did, meta in rows}

    @write
    def delete(self, dataset_ids: Sequence[str]) -> int:
        """Remove `dataset_ids` and their rows, values and statistics, in one transaction.
        An id that is already gone is skipped, so an interrupted delete can be run again. The
        shared series labels and the query cache stay. Returns how many datasets were removed."""
        ids = sorted(set(dataset_ids))
        if not ids:
            return 0
        with transaction(self._con) as con:
            (n,) = con.execute(
                "SELECT count(*) FROM datasets WHERE list_contains($ids, id)", {"ids": ids}
            ).fetchone()
            for did in ids:  # a table dataset's rows live in a table of their own
                if _TABLE_ID.match(did):
                    con.execute(f"DROP TABLE IF EXISTS {_table_name(did)}")
            for table, column in (
                ("dataset_rows", "dataset_id"), ("dist_rows", "dataset_id"),
                ("dist_columns", "dataset_id"), ("sample_values", "dataset_id"),
                ("op_statistics", "dataset"), ("datasets", "id"),
            ):  # fmt: skip
                con.execute(
                    f"DELETE FROM {table} WHERE list_contains($ids, {column})", {"ids": ids}
                )
        for hook in self.on_delete:
            hook(ids)
        return n

    def get(self, dataset_id: str) -> tuple[DatasetMeta, FetchResult]:
        meta = self.meta(dataset_id)
        if meta.representation == "distribution":
            raise ValueError(f"dataset {dataset_id} is a distribution; use get_distribution")
        if meta.representation == "samples":
            raise ValueError(f"dataset {dataset_id} is a windowless sample; use get_samples")
        if meta.representation == TABLE:
            raise ValueError(
                f"dataset {dataset_id} is a table ({(meta.table or {}).get('name')!r}), not a "
                "time series: read it in run_code (tn.table), draw its columns with "
                f"plot_data(table={{'dataset': '{dataset_id}', ...}})"
            )
        params = {"id": dataset_id}
        buckets = fetch_frame(
            self._con,
            """SELECT ts_ms, series_id, avg, min, max, count FROM dataset_rows
               WHERE dataset_id = $id ORDER BY series_id, ts_ms""",
            params,
            BUCKET_SCHEMA,
        )
        series = fetch_frame(
            self._con,
            """SELECT series_id, labels FROM series WHERE series_id IN (
                 SELECT DISTINCT series_id FROM dataset_rows WHERE dataset_id = $id)
               ORDER BY series_id""",
            params,
            SERIES_SCHEMA,
        )
        return meta, FetchResult(buckets, series)

    def interval(self, dataset_id: str) -> pl.DataFrame | None:
        """Per-row declared [lo, hi] (INTERVAL_SCHEMA), or None when no interval is declared."""
        meta = self.meta(dataset_id)
        if not meta.uncertainty or meta.uncertainty.get("exact"):
            return None
        return fetch_frame(
            self._con,
            """SELECT ts_ms, series_id, lo, hi FROM dataset_rows
               WHERE dataset_id = $id ORDER BY series_id, ts_ms""",
            {"id": dataset_id},
            INTERVAL_SCHEMA,
        )

    @write
    def put_distribution(
        self,
        *,
        source: str,
        rng: TimeRange,
        step_ms: int,
        resolution_ms: int,
        dist: DistResult,
        histogram: dict | None,
        n_min: int,
        lineage: Lineage | None = None,
        query_language: str = "promql",
        series_interval: dict | None = None,
    ) -> DatasetMeta:
        if lineage and lineage.uncertainty and not lineage.uncertainty.get("exact"):
            raise ValueError("a distribution has no lo/hi columns: only exact or undeclared")
        meta = DatasetMeta(
            id=self._new_id("d"),
            source=source,
            expr=dist.expr,
            start_ms=rng.start_ms,
            end_ms=rng.end_ms,
            step_ms=step_ms,
            resolution_ms=resolution_ms,
            representation="distribution",
            created_at_ms=self._clock(),
            n_min=n_min,
            scheme=dist.scheme.to_dict(),
            histogram=histogram,
            failed_spans=[list(f) for f in dist.failed],
            query_language=query_language,
            series_interval=series_interval,
            source_caveats=_union(dist.caveats, lineage.caveats if lineage else ()),
            **(lineage.fields() if lineage else {}),
        )
        with transaction(self._con) as con:
            self._insert_meta(meta)
            for name, table, sql in (
                ("_tn_dr", dist.rows,
                 "INSERT INTO dist_rows SELECT $id, ts_ms, series_id, bucket_lo, bucket_hi, count FROM _tn_dr"),
                ("_tn_dc", dist.columns,
                 "INSERT INTO dist_columns SELECT $id, ts_ms, series_id, n FROM _tn_dc"),
            ):  # fmt: skip
                con.register(name, arrow_stream(table))
                try:
                    con.execute(sql, {"id": meta.id})
                finally:
                    con.unregister(name)
            upsert_series(con, dist.series)
        return meta

    def get_distribution(self, dataset_id: str) -> tuple[DatasetMeta, DistResult]:
        meta = self.meta(dataset_id)
        if meta.representation != "distribution":
            raise ValueError(f"dataset {dataset_id} is {meta.representation}, not a distribution")
        params = {"id": dataset_id}
        rows = fetch_frame(
            self._con,
            """SELECT ts_ms, series_id, bucket_lo, bucket_hi, count FROM dist_rows
               WHERE dataset_id = $id ORDER BY series_id, ts_ms, bucket_lo, bucket_hi""",
            params,
            DIST_SCHEMA,
        )
        columns = fetch_frame(
            self._con,
            "SELECT ts_ms, series_id, n FROM dist_columns WHERE dataset_id = $id ORDER BY series_id, ts_ms",
            params,
            COLUMN_SCHEMA,
        )
        series = fetch_frame(
            self._con,
            """SELECT series_id, labels FROM series WHERE series_id IN (
                 SELECT DISTINCT series_id FROM dist_columns WHERE dataset_id = $id)
               ORDER BY series_id""",
            params,
            SERIES_SCHEMA,
        )
        scheme = BucketScheme.from_dict(meta.scheme)
        return meta, DistResult(
            rows, columns, series, scheme, meta.expr, tuple(meta.source_caveats)
        )

    @write
    def put_samples(
        self,
        *,
        source: str,
        expr: str,
        columns: Mapping[str, Sequence[float | None]],
        lineage: Lineage,
        row_labels: Sequence[str] | None = None,
    ) -> DatasetMeta:
        """A windowless sample dataset: the caller's columns of values, kept as supplied, in
        order, with None for a missing value. It has no time axis: start, end and steps are 0,
        and no window of time selects part of it. `row_labels` names the rows of a matrix (one per
        value of each column)."""
        if not columns:
            raise ValueError("a sample dataset needs at least one column")
        meta = DatasetMeta(
            id=self._new_id("d"),
            source=source,
            expr=expr,
            start_ms=0,
            end_ms=0,
            step_ms=0,
            resolution_ms=0,
            representation="samples",
            created_at_ms=self._clock(),
            **lineage.fields(),
        )
        # one bulk insert from an Arrow table (a row per executemany call took ~1 ms each)
        ix, label, value, row_label, row_ix = [], [], [], [], []
        for i, (name, values) in enumerate(columns.items()):
            for r, v in enumerate(values):
                ix.append(i)
                label.append(name)
                value.append(v)
                row_label.append(row_labels[r] if row_labels else None)
                row_ix.append(r)
        with transaction(self._con) as con:
            self._insert_meta(meta)
            table = pl.DataFrame(
                {"column_ix": ix, "label": label, "value": value, "row_label": row_label,
                 "row_ix": row_ix},
                schema={"column_ix": pl.Int32, "label": pl.String, "value": pl.Float64,
                        "row_label": pl.String, "row_ix": pl.Int32},
            )  # fmt: skip
            con.register("_tn_samples", arrow_stream(table))
            try:
                con.execute(
                    "INSERT INTO sample_values"
                    " (dataset_id, column_ix, label, value, row_label, row_ix)"
                    " SELECT $id, column_ix, label, value, row_label, row_ix FROM _tn_samples",
                    {"id": meta.id},
                )
            finally:
                con.unregister("_tn_samples")
        return meta

    def get_samples(self, dataset_id: str) -> tuple[DatasetMeta, dict[str, list[float | None]]]:
        meta = self.meta(dataset_id)
        if meta.representation != "samples":
            raise ValueError(f"dataset {dataset_id} is {meta.representation}, not a sample")
        rows = self._con.execute(
            "SELECT label, value FROM sample_values WHERE dataset_id = $id"
            " ORDER BY column_ix, row_ix",
            {"id": dataset_id},
        ).fetchall()
        columns: dict[str, list[float | None]] = {}
        for label, value in rows:
            columns.setdefault(label, []).append(value)
        return meta, columns

    def get_sample_row_labels(self, dataset_id: str) -> list[str] | None:
        """The matrix row names stored with a sample dataset, or None when rows are unnamed."""
        rows = self._con.execute(
            "SELECT row_label FROM sample_values WHERE dataset_id = $id AND column_ix = 0"
            " ORDER BY row_ix",
            {"id": dataset_id},
        ).fetchall()
        return None if not rows or rows[0][0] is None else [r[0] for r in rows]

    @write
    def put_table(
        self,
        *,
        source: str,
        expr: str,
        table: pl.DataFrame,
        info: dict,
        lineage: Lineage,
        start_ms: int = 0,
        end_ms: int = 0,
    ) -> DatasetMeta:
        """A table dataset (representation "table"): `table` stored as given, in a DuckDB table
        of its own. `info` is DatasetMeta.table without `columns` and `rows`, which are read off
        `table`. No time grid: start/end are the time column's range when it has one, else 0."""
        did = self._new_id("d")
        with transaction(self._con) as con:
            con.register("_tn_table", arrow_stream(table))
            try:
                con.execute(f"CREATE TABLE {_table_name(did)} AS SELECT * FROM _tn_table")
            finally:
                con.unregister("_tn_table")
            # the types as stored, which is what a reader gets back (DuckDB decodes dictionaries,
            # keeps timestamps in microseconds)
            stored = frame(con.sql(f"SELECT * FROM {_table_name(did)} LIMIT 0")).schema
            meta = DatasetMeta(
                id=did,
                source=source,
                expr=expr,
                start_ms=start_ms,
                end_ms=end_ms,
                step_ms=0,
                resolution_ms=0,
                representation=TABLE,
                created_at_ms=self._clock(),
                table={
                    **info,
                    "columns": [{"name": n, "type": arrow_type_name(t)} for n, t in stored.items()],
                    "rows": table.height,
                },
                source_caveats=list(lineage.caveats),
                **lineage.fields(),
            )
            self._insert_meta(meta)
        return meta

    def get_table(self, dataset_id: str) -> tuple[DatasetMeta, pl.DataFrame]:
        """A table dataset's meta and rows, in the order they were stored."""
        meta = self.meta(dataset_id)
        if meta.representation != TABLE:
            raise ValueError(f"dataset {dataset_id} is {meta.representation}, not a table")
        self._con.complete()
        rows = self._con.sql(f"SELECT * FROM {_table_name(dataset_id)} ORDER BY rowid")
        return meta, frame(rows)

    def series_count(self, dataset_id: str) -> int:
        representation = self.meta(dataset_id).representation
        if representation == "samples":
            return self._con.execute(
                "SELECT COUNT(DISTINCT column_ix) FROM sample_values WHERE dataset_id = $id",
                {"id": dataset_id},
            ).fetchone()[0]
        table = "dist_columns" if representation == "distribution" else "dataset_rows"
        row = self._con.execute(
            f"SELECT COUNT(DISTINCT series_id) FROM {table} WHERE dataset_id = $id",
            {"id": dataset_id},
        ).fetchone()
        return int(row[0]) if row else 0

    def series_labels_by_dataset(self) -> dict[str, list[dict]]:
        """dataset id -> the labels of each of its series (every dataset in the store)."""
        rows = self._con.execute(
            """SELECT d.dataset_id, s.labels FROM (
                 SELECT DISTINCT dataset_id, series_id FROM dataset_rows
                 UNION SELECT DISTINCT dataset_id, series_id FROM dist_columns) d
               JOIN series s ON s.series_id = d.series_id"""
        ).fetchall()
        out: dict[str, list[dict]] = {}
        for did, raw in rows:
            try:
                lb = json.loads(raw)
            except (TypeError, json.JSONDecodeError):
                continue
            if isinstance(lb, dict):
                out.setdefault(did, []).append(lb)
        return out

    @write
    def record_statistics(self, stats: list[dict]) -> None:
        """Remember evidence statistics an op emitted, with their variation `source` and how
        they were stated (interval, exact, params)."""
        rows = [
            (st["dataset"], st["name"], st.get("method") or "", float(st["value"]),
             st.get("source") or "", *_bounds(st.get("interval")), bool(st.get("exact")),
             _params_json(st.get("params")))
            for st in stats
            if isinstance(st.get("dataset"), str) and isinstance(st.get("name"), str)
            and isinstance(st.get("value"), int | float) and not isinstance(st["value"], bool)
        ]  # fmt: skip
        if rows:
            self._con.executemany(
                "INSERT OR IGNORE INTO op_statistics (dataset, name, method, value, source, lo, "
                "hi, exact, params) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                rows,
            )

    def labelled_statistics(self, datasets: list[str]) -> list[dict]:
        """Evidence statistics ops emitted for `datasets` with a variation source, as citable
        statistics (the op's wording; params as recorded), in the order they were recorded."""
        if not datasets:
            return []
        marks = ", ".join("?" for _ in datasets)
        rows = self._con.execute(
            f"SELECT dataset, name, method, value, source, lo, hi, exact, params "
            f"FROM op_statistics WHERE dataset IN ({marks}) AND source != ''",
            list(datasets),
        ).fetchall()
        out = []
        for did, name, method, value, source, lo, hi, exact, params in rows:
            st: dict = {"kind": "statistic", "dataset": did, "name": name, "value": value}
            if exact:
                st["exact"] = True
            elif lo is not None and hi is not None:
                st["interval"] = [lo, hi]
            else:
                st["uncertainty_unknown"] = True
            st |= {"method": method or "op result", "source": source}
            try:
                st["params"] = json.loads(params) if params else {}
            except (TypeError, json.JSONDecodeError):
                st["params"] = {}
            out.append(st)
        return out

    def statistic_methods(self, dataset: str, name: str) -> set[str]:
        """Methods ops recorded for a statistic `name` of `dataset` (empty: none emitted it)."""
        rows = self._con.execute(
            "SELECT DISTINCT method FROM op_statistics WHERE dataset=? AND name=? AND method!=''",
            (dataset, name),
        ).fetchall()
        return {r[0] for r in rows}

    def statistic_sources(
        self, dataset: str, name: str, method: str, value: float
    ) -> set[str] | None:
        """Variation sources ('' = none) ops gave the statistic `name` of `dataset`; None when no
        op emitted it.

        (dataset, name) identifies it; the cited value then narrows the rows (exact, else equal
        to the precision it was cited at, else every value) and the method only breaks ties: a
        finding's `method` is descriptive text an agent shortens or renames ("check_littles_law"
        for the op's long METHOD), never an identity. Several sources left = the ops disagree,
        which the caller reports as undetermined."""
        rows: list[tuple[str, float, str]] = self._con.execute(
            "SELECT DISTINCT method, value, source FROM op_statistics WHERE dataset=? AND name=?",
            (dataset, name),
        ).fetchall()
        if not rows:
            return None
        rows = _narrow_by_value(rows, float(value))
        want = _norm_method(method)
        same = [r for r in rows if want and _norm_method(r[0]) == want]
        return {r[2] for r in same or rows}


def _bounds(interval) -> tuple[float | None, float | None]:
    if (
        isinstance(interval, list | tuple)
        and len(interval) == 2
        and all(isinstance(v, int | float) and not isinstance(v, bool) for v in interval)
    ):
        return float(interval[0]), float(interval[1])
    return None, None


def _params_json(params) -> str | None:
    if not isinstance(params, dict):
        return None
    try:
        return json.dumps(params, separators=(",", ":"), default=str)
    except (TypeError, ValueError):
        return None


def _norm_method(method: str | None) -> str:
    return " ".join((method or "").lower().split())


def _cited_precision(value: float) -> float:
    """Half a unit in the last significant digit `value` was written with (as repr prints it)."""
    text = repr(abs(value))
    if "e" in text or "inf" in text or "nan" in text:
        return 0.0
    whole, _, frac = text.partition(".")
    frac = frac.rstrip("0")
    if frac:
        return 0.5 * 10.0 ** -len(frac)
    return 0.5 * 10.0 ** (len(whole) - len(whole.rstrip("0")))


cited_precision = _cited_precision


def _narrow_by_value(
    rows: list[tuple[str, float, str]], value: float
) -> list[tuple[str, float, str]]:
    """The rows whose value is the cited one: exact, else within the cited rounding, else all."""
    exact = [r for r in rows if r[1] == value]
    if exact:
        return exact
    tol = _cited_precision(value)
    near = [r for r in rows if abs(r[1] - value) <= tol * (1 + 1e-9)]
    return near or rows
