"""A run's ingest as a plan, for a daemon that stores outputs itself (the Rust daemon).

The Python daemon ingests a finished run in-process (`RunExchange.ingest_run`). The Rust daemon
has no polars: it asks the run's kernel (`kernel.ingest`, `kernels.loop`) to read the outputs
back, and the kernel answers with what `ingest_run` would store, so the checks, normalisation,
lineage, uncertainty status and series identity are this one code path. `PlanExchange` is
`RunExchange` with its store calls recorded instead of made:

    {"outputs": [{"name", "op": put | put_distribution | put_table, "args": {...},
                  "tables": {"rows": path, "series": path, "columns": path},
                  "representation", "rows", "parents", "caveats"}],
     "issues": [{"name", "code", "message"}]}

`args` are the store call's keyword arguments as JSON (`rng` as [start_ms, end_ms], `lineage` as
its fields with `caveats`, a distribution's `scheme` and `expr`); `tables` are Arrow IPC files
under `<run>/.ingest/` with the store's schemas (BUCKET_SCHEMA plus lo/hi with a declared
interval; DIST_SCHEMA, COLUMN_SCHEMA; SERIES_SCHEMA). A prediction's parent fit is `@<output
name>` until the daemon has stored that fit (fits come first). `caveats` are what the store would
record as the dataset's source_caveats.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Any

import polars as pl

from telemetry_nerd.datasets.store import Lineage
from telemetry_nerd.exchange import fmt
from telemetry_nerd.exchange.run import RunExchange
from telemetry_nerd.exchange.tables import write_ipc

PLAN_DIR = ".ingest"


@dataclass
class _Planned:
    """Stands in for the DatasetMeta a store call returns."""

    id: str
    representation: str
    source_caveats: list[str]
    meta: dict


def _union(*groups) -> list[str]:
    return list(dict.fromkeys(c for g in groups for c in g))


def _lineage(lineage: Lineage) -> dict:
    return {**lineage.fields(), "caveats": list(lineage.caveats)}


class PlanExchange(RunExchange):
    def __init__(self, root: Path) -> None:
        super().__init__(None, root)  # type: ignore[arg-type]
        self.outputs: list[dict] = []
        self._metas: dict[str, dict] = {}
        self._dir: Path | None = None
        self._name: str | None = None

    # ingest one output at a time: the name the next store call is for
    def _ingest_one(self, ctx, out_dir, name, raw, done):  # type: ignore[no-untyped-def]
        self._name = name
        return super()._ingest_one(ctx, out_dir, name, raw, done)

    def _done(self, run: Path) -> dict[str, str]:
        self._dir = run / PLAN_DIR
        self._dir.mkdir(exist_ok=True)
        return {}

    def _record(self, run: Path, done: dict[str, str]) -> None:
        pass

    def _stored_meta(self, dataset_id: str) -> dict:
        return self._metas[dataset_id]

    def _tables(self, frames: dict[str, pl.DataFrame]) -> dict[str, str]:
        assert self._dir is not None and self._name is not None
        out = {}
        for t, frame in frames.items():
            path = self._dir / fmt.table_file(self._name, t)
            write_ipc(path, frame)
            out[t] = str(path)
        return out

    def _plan(self, op: str, args: dict, frames: dict, representation: str, caveats: list) -> Any:
        assert self._name is not None
        pid = f"@{self._name}"
        lineage = args["lineage"]
        meta = {
            "representation": representation,
            "source_caveats": caveats,
            "fit": lineage.get("fit"),
            "uncertainty": lineage.get("uncertainty"),
        }
        self._metas[pid] = meta
        self.outputs.append(
            {
                "name": self._name,
                "op": op,
                "args": args,
                "tables": self._tables(frames),
                "representation": representation,
                "caveats": caveats,
            }
        )
        return _Planned(pid, representation, caveats, meta)

    def _put(self, *, result, rng, lineage, representation="bucket_agg", **kw) -> Any:
        caveats = _union(
            lineage.caveats, kw.pop("caveats", ()), [f"source_warning:{n}" for n in result.notes]
        )
        args = {**kw, "rng": [rng.start_ms, rng.end_ms], "representation": representation,
                "lineage": _lineage(lineage)}  # fmt: skip
        frames = {"rows": result.buckets, "series": result.series}
        return self._plan("put", args, frames, representation, caveats)

    def _put_distribution(self, *, dist, rng, lineage, **kw) -> Any:
        caveats = _union(dist.caveats, lineage.caveats)
        args = {**kw, "rng": [rng.start_ms, rng.end_ms], "expr": dist.expr,
                "scheme": dist.scheme.to_dict(), "lineage": _lineage(lineage)}  # fmt: skip
        frames = {"rows": dist.rows, "columns": dist.columns, "series": dist.series}
        return self._plan("put_distribution", args, frames, fmt.DISTRIBUTION, caveats)

    def _put_table(self, *, table, lineage, **kw) -> Any:
        args = {**kw, "lineage": _lineage(lineage)}
        return self._plan("put_table", args, {"rows": table}, fmt.TABLE, list(lineage.caveats))


def plan_ingest(run_dir: str | Path, node: str) -> dict:
    """What `RunExchange.ingest_run(node, succeeded=True)` would store, as a plan (above)."""
    run = Path(run_dir)
    px = PlanExchange(run.parent)
    if run.name != node:
        raise ValueError(f"run dir {run} is not code node {node}'s")
    res = px.ingest_run(node, succeeded=True)
    rows = {d.name: d for d in res.datasets}
    for o in px.outputs:
        d = rows[o["name"]]
        o["rows"], o["parents"] = d.rows, list(d.parents)
    return {
        "outputs": px.outputs,
        "issues": [{"name": i.name, "code": i.code, "message": i.message} for i in res.issues],
    }
