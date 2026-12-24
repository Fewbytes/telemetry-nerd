"""Compute side of the data handoff (spec 3.3): a read-only dataset store over the input
directories the daemon exported. Compute never opens the daemon's DuckDB or SQLite files.

One directory per dataset, in the tier-2 exchange format: `<id>.meta.json` (the exchange keys plus
`dataset`, the daemon's DatasetMeta exactly) and uncompressed Arrow IPC files `<id>.arrow` (rows;
with `lo`/`hi` when an interval is declared), `<id>.series.arrow`, `<id>.columns.arrow`
(distributions). Tables are read memory-mapped (`exchange.tables.read_ipc`), so workers share the
pages through the page cache.

`InputView` answers the subset of `DatasetStore` the sync halves read: `meta`, `get`,
`get_distribution`, `interval`, `exists`, `series_count`, `list_metas` (only the inputs)."""

from __future__ import annotations

from pathlib import Path

import orjson
import polars as pl

from telemetry_nerd.datasets.store import INTERVAL_SCHEMA, DatasetMeta
from telemetry_nerd.exchange import fmt
from telemetry_nerd.exchange.tables import read_ipc
from telemetry_nerd.model.distribution import BucketScheme, DistResult
from telemetry_nerd.model.errors import NotFound
from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA, FetchResult, conform

_META_FIELDS = frozenset(DatasetMeta.__dataclass_fields__)


def meta_path(directory: Path, handle: str) -> Path:
    return directory / fmt.meta_file(handle)


def table_path(directory: Path, handle: str, table: str = "rows") -> Path:
    return directory / fmt.table_file(handle, table)


def read_meta_doc(directory: Path, handle: str) -> dict:
    return orjson.loads(meta_path(directory, handle).read_bytes())


class InputView:
    """The datasets of one request, by id. Read-only: a write is a programming error."""

    def __init__(self, inputs: dict[str, Path]) -> None:
        self._dirs = {h: Path(d) for h, d in inputs.items()}
        self._metas: dict[str, DatasetMeta] = {}
        self._docs: dict[str, dict] = {}
        self._tables: dict[tuple[str, str], pl.DataFrame] = {}

    def _dir(self, dataset_id: str) -> Path:
        d = self._dirs.get(dataset_id)
        if d is None:
            raise NotFound(f"dataset {dataset_id} not found")
        return d

    def doc(self, dataset_id: str) -> dict:
        if dataset_id not in self._docs:
            self._docs[dataset_id] = read_meta_doc(self._dir(dataset_id), dataset_id)
        return self._docs[dataset_id]

    def _table(self, dataset_id: str, table: str) -> pl.DataFrame:
        key = (dataset_id, table)
        if key not in self._tables:
            self._tables[key] = read_ipc(table_path(self._dir(dataset_id), dataset_id, table))
        return self._tables[key]

    # --- the DatasetStore subset ----------------------------------------------------------------
    def meta(self, dataset_id: str) -> DatasetMeta:
        if dataset_id not in self._metas:
            raw = self.doc(dataset_id)["dataset"]
            self._metas[dataset_id] = DatasetMeta(
                **{k: v for k, v in raw.items() if k in _META_FIELDS}
            )
        return self._metas[dataset_id]

    def exists(self, dataset_id: str) -> bool:
        return dataset_id in self._dirs

    def list_metas(self) -> list[DatasetMeta]:
        return [self.meta(h) for h in self._dirs if self.doc(h).get("kind") == "dataset"]

    def get(self, dataset_id: str) -> tuple[DatasetMeta, FetchResult]:
        meta = self.meta(dataset_id)
        if meta.representation == "distribution":
            raise ValueError(f"dataset {dataset_id} is a distribution; use get_distribution")
        if meta.representation in ("samples", "table"):
            raise ValueError(f"dataset {dataset_id} is {meta.representation}, not a time series")
        rows = self._table(dataset_id, "rows")
        buckets = conform(rows, BUCKET_SCHEMA) if rows.columns != list(BUCKET_SCHEMA) else rows
        return meta, FetchResult(buckets, self._table(dataset_id, "series"))

    def interval(self, dataset_id: str) -> pl.DataFrame | None:
        meta = self.meta(dataset_id)
        if not meta.uncertainty or meta.uncertainty.get("exact"):
            return None
        return conform(self._table(dataset_id, "rows"), INTERVAL_SCHEMA)

    def get_distribution(self, dataset_id: str) -> tuple[DatasetMeta, DistResult]:
        meta = self.meta(dataset_id)
        if meta.representation != "distribution":
            raise ValueError(f"dataset {dataset_id} is {meta.representation}, not a distribution")
        return meta, DistResult(
            self._table(dataset_id, "rows"),
            self._table(dataset_id, "columns"),
            self._table(dataset_id, "series"),
            BucketScheme.from_dict(meta.scheme),
            meta.expr,
            tuple(meta.source_caveats),
        )

    def series_count(self, dataset_id: str) -> int:
        meta = self.meta(dataset_id)
        if meta.representation == "distribution":
            return self._table(dataset_id, "columns")["series_id"].n_unique()
        return self._table(dataset_id, "rows")["series_id"].n_unique()

    # --- frames that are no dataset (a profile's hourly history) --------------------------------
    def frame(self, handle: str) -> tuple[pl.DataFrame, pl.DataFrame]:
        """(rows, series) of a frame input: BUCKET_SCHEMA rows and SERIES_SCHEMA series."""
        return (
            conform(self._table(handle, "rows"), BUCKET_SCHEMA),
            conform(self._table(handle, "series"), SERIES_SCHEMA),
        )


def write_frame_output(out_dir: Path, name: str, result: FetchResult, extra: dict) -> Path:
    """An output table for the daemon to ingest (spec 2.6 `outputs`): the same layout as an input,
    `kind: frame`, under `<out_dir>/<name>/`."""
    d = out_dir / name
    d.mkdir(parents=True, exist_ok=True)
    files = write_tables(d, name, {"rows": result.buckets, "series": result.series})
    doc = {"version": fmt.VERSION, "kind": "frame", "handle": name, "tables": files, **extra}
    meta_path(d, name).write_bytes(orjson.dumps(doc))  # written last: its presence commits
    return d


def write_tables(directory: Path, handle: str, tables: dict[str, pl.DataFrame]) -> dict[str, str]:
    """Uncompressed IPC files, not fsynced (spec 3.4: compute scratch is a cache); a reader
    sees them only after the directory or the meta file appears."""
    files = {}
    for t, table in tables.items():
        files[t] = fmt.table_file(handle, t)
        table.write_ipc(directory / files[t], compression="uncompressed")
    return files


def read_frame_output(directory: Path, name: str) -> tuple[FetchResult, dict]:
    """The daemon's read of an output: checked against the bucket and series schemas."""
    doc = read_meta_doc(directory, name)
    if doc.get("version") != fmt.VERSION or doc.get("kind") != "frame":
        raise ValueError(f"compute output {name}: unexpected meta {doc.get('version')!r}")
    rows = pl.read_ipc(table_path(directory, name, "rows"), memory_map=False)
    series = pl.read_ipc(table_path(directory, name, "series"), memory_map=False)
    for want, frame in ((BUCKET_SCHEMA, rows), (SERIES_SCHEMA, series)):
        if missing := [c for c in want if c not in frame.columns]:
            raise ValueError(f"compute output {name}: missing columns {missing}")
    return FetchResult(conform(rows, BUCKET_SCHEMA), conform(series, SERIES_SCHEMA)), doc
