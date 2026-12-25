"""Tier-2 run directories without a daemon, for the Python halves of the exchange: the kernel's
`tn` and the ingest plan (`exchange.plan.plan_ingest`).

`Runs` stands in for the daemon's side of spec 5.2: `prepare(node, handles)` writes a run dir the
way `App::prepare_run` does (rust/tn-app/src/code.rs: inputs in the exchange format, `run.json`
last), and `ingest(node)` asks for the plan and keeps each planned output as a dataset the way
`App::code_ingest` stores it, so a later run can take it as an input (the uncertainty status
chains, spec 5.3)."""

from __future__ import annotations

import dataclasses
import itertools
import shutil
from pathlib import Path

import polars as pl

from telemetry_nerd.datasets.store import DatasetMeta
from telemetry_nerd.exchange import fmt
from telemetry_nerd.exchange.plan import plan_ingest
from telemetry_nerd.exchange.tables import read_ipc
from telemetry_nerd.model.distribution import COLUMN_SCHEMA, DIST_SCHEMA
from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA

STEP = 60_000


@dataclasses.dataclass
class Stored:
    meta: DatasetMeta
    tables: dict[str, pl.DataFrame]


class Runs:
    def __init__(self, root: Path, unit: str | None = "s") -> None:
        self.root = Path(root) / "runs"
        self.datasets: dict[str, Stored] = {}
        self._ids = itertools.count(1)
        self._unit = unit  # the catalog's unit of a query dataset (App::unit_of)

    # --- datasets -------------------------------------------------------------------------------
    def put(self, meta: DatasetMeta, tables: dict[str, pl.DataFrame]) -> str:
        self.datasets[meta.id] = Stored(meta, tables)
        return meta.id

    def new_id(self) -> str:
        return f"d{next(self._ids)}"

    def put_ts(self, **kw) -> str:
        """Two series over two steps, one null bucket, one partial cell (`partial` caveat)."""
        buckets = pl.DataFrame(
            {
                "ts_ms": [STEP, 2 * STEP, STEP, 2 * STEP],
                "series_id": ["s0", "s0", "s1", "s1"],
                "avg": [1.5, None, 3.0, 4.0],
                "min": [1.0, None, 2.0, 3.5],
                "max": [2.0, None, 4.0, 4.5],
                "count": [4, 0, 4, 4],
            },
            schema=BUCKET_SCHEMA,
        )
        series = pl.DataFrame(
            {"series_id": ["s0", "s1"], "labels": ['{"pod":"a"}', '{"pod":"b"}']},
            schema=SERIES_SCHEMA,
        )
        meta = DatasetMeta(
            id=self.new_id(), source="vm", expr="rate(x[1m])", start_ms=0, end_ms=2 * STEP,
            step_ms=STEP, resolution_ms=15_000, partial=1, **kw,
        )  # fmt: skip
        return self.put(meta, {"rows": buckets, "series": series})

    def put_dist(self) -> str:
        """A classic histogram, le 1 and +Inf, over two steps."""
        inf = float("inf")
        rows = pl.DataFrame(
            {
                "ts_ms": [STEP, STEP, 2 * STEP, 2 * STEP],
                "series_id": ["h0"] * 4,
                "bucket_lo": [-inf, 1.0, -inf, 1.0],
                "bucket_hi": [1.0, inf, 1.0, inf],
                "count": [3.0, 2.0, 0.0, 0.0],
            },
            schema=DIST_SCHEMA,
        )
        cols = pl.DataFrame(
            {"ts_ms": [STEP, 2 * STEP], "series_id": ["h0", "h0"], "n": [5.0, 0.0]},
            schema=COLUMN_SCHEMA,
        )
        series = pl.DataFrame({"series_id": ["h0"], "labels": ["{}"]}, schema=SERIES_SCHEMA)
        meta = DatasetMeta(
            id=self.new_id(), source="vm", expr="lat_bucket", start_ms=0, end_ms=2 * STEP,
            step_ms=STEP, resolution_ms=15_000, representation="distribution", n_min=20,
            scheme={"kind": "classic", "edges": [1.0], "schema": None, "per_decade": None,
                    "width": None, "offset": None, "description": "classic le buckets: 1"},
            histogram={"selector": "lat_bucket", "by": []},
        )  # fmt: skip
        return self.put(meta, {"rows": rows, "columns": cols, "series": series})

    # --- the daemon's side of a run -------------------------------------------------------------
    def run_dir(self, node: str) -> Path:
        return self.root / fmt.check_id(node, "code node id")

    def prepare(self, node: str, handles: list[str]) -> Path:
        handles = list(dict.fromkeys(handles))
        run = self.run_dir(node)
        if run.exists():
            shutil.rmtree(run)
        (run / fmt.INPUTS).mkdir(parents=True)
        (run / fmt.OUTPUTS).mkdir()
        for h in handles:
            self._export(run / fmt.INPUTS, h)
        fmt.write_json_atomic(
            run / fmt.MANIFEST, {"version": fmt.VERSION, "code_node": node, "inputs": handles}
        )
        return run

    def _export(self, inputs: Path, handle: str) -> None:
        s = self.datasets[handle]
        files = {}
        for t, frame in s.tables.items():
            files[t] = fmt.table_file(handle, t)
            frame.write_ipc(inputs / files[t], compression="uncompressed")
        meta = s.meta
        caveats = list(meta.source_caveats)
        if meta.partial:
            caveats.append("partial")
        if meta.failed_spans:
            caveats.append("failed_spans")
        unit = meta.unit if (meta.unit or meta.producer) else self._unit
        doc = {k: v for k, v in dataclasses.asdict(meta).items() if k != "id"}
        doc |= {
            "version": fmt.VERSION, "handle": handle, "unit": unit,
            "caveats": list(dict.fromkeys(caveats)), "tables": files,
            "rows": s.tables["rows"].height if s.tables else 0,
        }  # fmt: skip
        fmt.write_json_atomic(inputs / fmt.meta_file(handle), doc)

    def ingest(self, node: str) -> dict:
        """The plan, with each output stored as a dataset: `plan["stored"][name]` is its id."""
        plan = plan_ingest(self.run_dir(node), node)
        done: dict[str, str] = {}
        for o in plan["outputs"]:
            a, lin = o["args"], o["args"]["lineage"]
            parents = [done.get(p[1:], p) if p.startswith("@") else p for p in lin["parents"]]
            tables = {t: read_ipc(Path(p)) for t, p in o["tables"].items()}
            rng = a.get("rng", [0, 0])
            meta = DatasetMeta(
                id=self.new_id(), source=a.get("source", "code"), expr=a.get("expr", ""),
                start_ms=rng[0], end_ms=rng[1], step_ms=a.get("step_ms", 0),
                resolution_ms=a.get("resolution_ms", 0), representation=o["representation"],
                source_caveats=list(o["caveats"]), producer=lin.get("producer"), parents=parents,
                unit=lin.get("unit"), uncertainty=lin.get("uncertainty"), fit=lin.get("fit"),
                scheme=a.get("scheme"), n_min=a.get("n_min"), histogram=a.get("histogram"),
            )  # fmt: skip
            done[o["name"]] = self.put(meta, tables)
            o["parents"] = parents
        plan["stored"] = done
        return plan


def outputs(run: Path) -> list[Path]:
    return list((run / fmt.OUTPUTS).iterdir())
