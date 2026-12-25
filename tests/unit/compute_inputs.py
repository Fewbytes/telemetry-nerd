"""Compute requests without a daemon: datasets written as the daemon exports them (spec 3.3, the
layout `compute.view.InputView` reads), and a method run through the same encoding the worker
reads off the wire (`compute.handlers.handle`).

    inputs = Inputs(tmp_path)
    d = inputs.put(DatasetMeta(id="d1", source="default", expr="up", ...), fetch_result)
    out = inputs.call("diagnostics.summary", {"dataset": d})
"""

from __future__ import annotations

import dataclasses
from pathlib import Path
from typing import Any

import orjson

from telemetry_nerd.compute import protocol as P
from telemetry_nerd.compute.handlers import handle
from telemetry_nerd.compute.view import meta_path, write_tables
from telemetry_nerd.datasets.store import DatasetMeta
from telemetry_nerd.exchange import fmt
from telemetry_nerd.model.series import FetchResult


def dataset_meta(id: str, expr: str, start_ms: int, end_ms: int, step_ms: int, **kw) -> DatasetMeta:
    """A query dataset's meta as the daemon stores it (source `default`, 15 s series interval)."""
    kw.setdefault("source", "default")
    kw.setdefault("resolution_ms", 15_000)
    return DatasetMeta(id=id, expr=expr, start_ms=start_ms, end_ms=end_ms, step_ms=step_ms, **kw)


class Inputs:
    """The exported inputs of compute requests under `root`, and the call that reads them."""

    def __init__(self, root: Path) -> None:
        self.root = Path(root)
        self.dirs: dict[str, Path] = {}
        self._calls = 0

    def put(self, meta: DatasetMeta, result: FetchResult) -> str:
        """Export `result` under `meta.id`, in the order the daemon exports it: rows by
        (series_id, ts_ms), series by series_id (rust/tn-app/src/dataset_store.rs)."""
        d = self.root / "inputs" / meta.id
        d.mkdir(parents=True)
        tables = {
            "rows": result.buckets.sort("series_id", "ts_ms"),
            "series": result.series.sort("series_id"),
        }
        files = write_tables(d, meta.id, tables)
        doc = {
            "version": fmt.VERSION, "handle": meta.id, "tables": files, "kind": "dataset",
            "dataset": dataclasses.asdict(meta), "rows": result.buckets.height,
        }  # fmt: skip
        meta_path(d, meta.id).write_bytes(orjson.dumps(doc))
        self.dirs[meta.id] = d
        return meta.id

    def call(
        self, method: str, args: dict[str, Any], *, now_ms: int | None = None, **ctx: Any
    ) -> Any:
        """`method` over every input put so far; its answer's value, as the daemon decodes it."""
        self._calls += 1
        out = self.root / "out" / str(self._calls)
        out.mkdir(parents=True)
        params = {
            "inputs": {h: {"dir": str(d)} for h, d in self.dirs.items()},
            "out_dir": str(out), "now_ms": now_ms, "ctx": ctx, "args": args,
        }  # fmt: skip
        result = handle(method, P.decode_as(P.encode(params), P.Params))
        return P.decode_as(P.encode(result), P.Result).value
