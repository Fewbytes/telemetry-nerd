"""Daemon side of the data handoff (spec 3.3, 3.4): the per-dataset Arrow IPC export cache.

`<scratch>/inputs/<id>/` holds one dataset in the exchange format (`compute.view`). Datasets are
immutable, so an export is a cache: written once on its first compute use (temp dir, then
rename), reused by every later call and every worker, deleted with its dataset, and trimmed
least-recently-used above `TN_COMPUTE_CACHE` (default 2 GiB). Nothing is fsynced.

`<scratch>/req/<n>/` holds one request's frame inputs (a profile's fetched history) and its
outputs; the daemon deletes it after ingesting, and every leftover at startup.

Threads: the export reads through the DatasetStore, whose DuckDB connection is per thread
(`datasets.db.ThreadConnections`), so any thread may export. The in-memory index has its own lock.
"""

from __future__ import annotations

import itertools
import os
import shutil
import tempfile
import threading
from collections import OrderedDict
from pathlib import Path

import orjson
import polars as pl

from telemetry_nerd.compute.view import meta_path, write_tables
from telemetry_nerd.datasets.store import DatasetMeta, DatasetStore
from telemetry_nerd.exchange import fmt
from telemetry_nerd.model.series import FetchResult

DEFAULT_CACHE_BYTES = 2 << 30
INPUTS = "inputs"
REQ = "req"


def _dir_size(d: Path) -> int:
    try:
        return sum(f.stat().st_size for f in d.iterdir() if f.is_file())
    except OSError:
        return 0


def _cache_bytes() -> int:
    raw = os.environ.get("TN_COMPUTE_CACHE", "").strip()
    if not raw:
        return DEFAULT_CACHE_BYTES
    units = {"k": 1 << 10, "m": 1 << 20, "g": 1 << 30}
    mult = units.get(raw[-1].lower(), 1)
    return int(float(raw[:-1] if raw[-1].lower() in units else raw) * mult)


def dataset_tables(store: DatasetStore, meta: DatasetMeta) -> dict[str, pl.DataFrame]:
    """The tables of one dataset as the tier-2 export writes them (exchange.run._export)."""
    rep = meta.representation
    if rep in fmt.TIME_SERIES:
        _, res = store.get(meta.id)
        rows = res.buckets
        interval = store.interval(meta.id)
        if interval is not None:
            rows = rows.with_columns(interval["lo"], interval["hi"])
        return {"rows": rows, "series": res.series}
    if rep == fmt.DISTRIBUTION:
        _, dist = store.get_distribution(meta.id)
        return {"rows": dist.rows, "columns": dist.columns, "series": dist.series}
    if rep == "quantile":
        _, res = store.get(meta.id)
        return {"rows": res.buckets, "series": res.series}
    return {}  # estimate, samples, table: the meta alone (no compute call reads their rows)


class InputCache:
    def __init__(self, root: Path, store: DatasetStore, max_bytes: int | None = None) -> None:
        self.root = Path(root)
        self.store = store
        self.max_bytes = _cache_bytes() if max_bytes is None else max_bytes
        # exports live under the store's token: a new store on this data dir (a deleted
        # series.duckdb, an in-memory test store) reuses dataset ids, never their exports
        self.inputs = self.root / INPUTS / store.token()
        self.req_root = self.root / REQ
        self._lock = threading.Lock()
        self._index: OrderedDict[str, int] = OrderedDict()  # id -> bytes, least recent first
        self._seq = itertools.count(1)
        self.inputs.mkdir(parents=True, exist_ok=True)
        for other in self.inputs.parent.iterdir():
            if other != self.inputs:
                shutil.rmtree(other, ignore_errors=True)
        shutil.rmtree(self.req_root, ignore_errors=True)  # a crash leaves req dirs (spec 3.4)
        self.req_root.mkdir(parents=True, exist_ok=True)
        found = []
        for d in self.inputs.iterdir():
            if d.name.startswith(fmt.TMP_PREFIX):
                shutil.rmtree(d, ignore_errors=True)
            elif d.is_dir():
                found.append((d.stat().st_mtime, d.name, _dir_size(d)))
        for _, name, size in sorted(found):
            self._index[name] = size
        self.exports = 0  # exports written (cache misses), for tests and measurements

    # --- datasets -------------------------------------------------------------------------------
    def path(self, dataset_id: str) -> Path:
        return self.inputs / fmt.check_id(dataset_id, "dataset id")

    def ensure(self, dataset_id: str) -> Path:
        """The export of `dataset_id`, written now on a miss."""
        d = self.path(dataset_id)
        with self._lock:
            if dataset_id in self._index and d.is_dir():
                self._index.move_to_end(dataset_id)
                return d
        meta = self.store.meta(dataset_id)
        size = self._write(d, dataset_id, {"kind": "dataset", "dataset": meta.to_dict()},
                           dataset_tables(self.store, meta))  # fmt: skip
        with self._lock:
            self._index[dataset_id] = size
            self._index.move_to_end(dataset_id)
        self._trim(keep=dataset_id)
        return d

    def ensure_frame(self, handle: str, result: FetchResult) -> Path:
        """A cached frame that is no dataset (a profile's hourly history), under a handle the
        caller makes immutable (it names the profile and its computation time)."""
        d = self.path(handle)
        with self._lock:
            if handle in self._index and d.is_dir():
                self._index.move_to_end(handle)
                return d
        size = self._write(d, handle, {"kind": "frame"},
                           {"rows": result.buckets, "series": result.series})  # fmt: skip
        with self._lock:
            self._index[handle] = size
        self._trim(keep=handle)
        return d

    def _write(self, final: Path, handle: str, doc: dict, tables: dict[str, pl.DataFrame]) -> int:
        tmp = Path(tempfile.mkdtemp(prefix=f"{fmt.TMP_PREFIX}{handle}.", dir=self.inputs))
        try:
            files = write_tables(tmp, handle, tables)
            body = {"version": fmt.VERSION, "handle": handle, "tables": files, **doc}
            if tables:
                body["rows"] = tables["rows"].height
            meta_path(tmp, handle).write_bytes(orjson.dumps(body))
            size = _dir_size(tmp)
            try:
                os.rename(tmp, final)
            except OSError:  # another thread exported it first: same immutable data
                shutil.rmtree(tmp, ignore_errors=True)
            else:
                self.exports += 1
            return size
        except BaseException:
            shutil.rmtree(tmp, ignore_errors=True)
            raise

    def forget(self, dataset_ids) -> None:
        """Delete the exports of deleted datasets (DatasetStore.delete, workspace delete)."""
        for did in dataset_ids:
            with self._lock:
                self._index.pop(did, None)
            try:
                shutil.rmtree(self.path(did), ignore_errors=True)
            except ValueError:
                continue

    def _trim(self, keep: str) -> None:
        with self._lock:
            total = sum(self._index.values())
            victims = []
            for did in list(self._index):
                if total <= self.max_bytes:
                    break
                if did == keep:
                    continue
                total -= self._index.pop(did)
                victims.append(did)
        for did in victims:
            # a worker may still read it: its mmap keeps the unlinked inode alive
            shutil.rmtree(self.inputs / did, ignore_errors=True)

    def total_bytes(self) -> int:
        with self._lock:
            return sum(self._index.values())

    # --- requests -------------------------------------------------------------------------------
    def request_dir(self) -> Path:
        d = self.req_root / f"{self.inputs.name}-{next(self._seq)}"
        shutil.rmtree(d, ignore_errors=True)
        (d / "out").mkdir(parents=True)
        (d / "in").mkdir()
        return d

    def request_frame(self, req: Path, handle: str, result: FetchResult) -> Path:
        """A frame input for one request only (deleted with the request directory)."""
        d = req / "in" / handle
        d.mkdir(parents=True)
        files = write_tables(d, handle, {"rows": result.buckets, "series": result.series})
        body = {"version": fmt.VERSION, "handle": handle, "kind": "frame", "tables": files}
        meta_path(d, handle).write_bytes(orjson.dumps(body))
        return d

    @staticmethod
    def done(req: Path) -> None:
        shutil.rmtree(req, ignore_errors=True)
