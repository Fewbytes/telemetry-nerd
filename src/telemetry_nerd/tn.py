"""tn: workspace data inside a tier-2 kernel (spec §5.2).

    import telemetry_nerd.tn as tn
    tn.inputs                       # handles declared by run_code(inputs=[...])
    d = tn.inputs[0]                # a dataset handle, e.g. "d_06hbqgxgtpz0drqx"
    df = tn.dataset(d)              # polars, memory-mapped (arrow=True: pyarrow, if installed)
    tn.meta(d)                      # unit, step_ms, representation, caveats, uncertainty, ...
    tn.put(out, {"like": d, "uncertainty": {"method": "bootstrap", "level": 0.95}})
    tn.put_fit("linear", {"slope": {"value": 2.1, "interval": [1.8, 2.4]}}, method="OLS",
               diagnostics={"durbin_watson": 1.9})
    acc = tn.table("accidents")     # an imported table (table_import), by name or handle
    tn.put_table(by_hour, key=["hour"], exact=["n"],
                 intervals={"share": ["lo", "hi"]}, uncertainty={"method": "Wilson score", "level": 0.95})

The run directory comes from TN_RUN_DIR (set per run). Everything goes through `_transport()`
so a socket stream can replace the files later without changing these calls. Imports stay
light: polars loads on first use. pyarrow is optional (the `analysis` extra): tn takes a
pyarrow Table or a pandas DataFrame when the code has one, and imports pyarrow only then.
"""

from __future__ import annotations

import os
from collections.abc import Mapping
from pathlib import Path
from typing import Any

from telemetry_nerd.exchange import fmt
from telemetry_nerd.exchange.fmt import ExchangeError as TnError

__all__ = ["TnError", "dataset", "inputs", "meta", "put", "put_fit", "put_table", "table"]  # noqa: F822 (inputs: module __getattr__)


class _FileTransport:
    """Run directory written by the daemon (inputs) and by this kernel (outputs)."""

    def __init__(self, run_dir: Path) -> None:
        self.run_dir = run_dir
        manifest = fmt.read_manifest(run_dir)
        self.inputs: tuple[str, ...] = tuple(manifest.get("inputs") or ())

    def input_meta(self, handle: str) -> dict:
        if handle not in self.inputs:
            raise fmt.undeclared_error(handle, self.inputs)
        return fmt.read_json(self.run_dir / fmt.INPUTS / fmt.meta_file(handle))

    def read_table(self, handle: str, table: str):
        from telemetry_nerd.exchange.tables import read_ipc

        tables = self.input_meta(handle).get("tables") or {}
        if table not in tables:
            raise TnError(f"{handle} has no table {table!r}; it has: {', '.join(tables) or 'none'}")
        return read_ipc(self.run_dir / fmt.INPUTS / tables[table])

    def taken(self) -> set[str]:
        out = self.run_dir / fmt.OUTPUTS
        return (
            {p.name.split(".", 1)[0] for p in out.iterdir() if not p.name.startswith(".")}
            if out.exists()
            else set()
        )

    def write_output(self, name: str, tables: Mapping[str, Any], meta: dict) -> None:
        from telemetry_nerd.exchange.tables import write_tables

        out = self.run_dir / fmt.OUTPUTS
        out.mkdir(exist_ok=True)
        files, size = write_tables(out, name, tables)
        rows = tables["rows"].height if "rows" in tables else 0
        # the meta file commits the output: written last, atomically
        fmt.write_json_atomic(
            out / fmt.meta_file(name), {**meta, "files": files, "rows": rows, "bytes": size}
        )


def _transport() -> _FileTransport:
    run_dir = os.environ.get(fmt.ENV_RUN_DIR)
    if not run_dir:
        raise TnError(f"{fmt.ENV_RUN_DIR} is not set: tn works inside a run_code run")
    return _FileTransport(Path(run_dir))


def __getattr__(name: str) -> Any:
    if name == "inputs":  # per run: the kernel persists across runs, TN_RUN_DIR changes
        return _transport().inputs
    raise AttributeError(f"module 'telemetry_nerd.tn' has no attribute {name!r}")


def meta(handle: str) -> dict:
    """Meta of a declared input: representation, unit, step_ms, resolution_ms, start_ms,
    end_ms, source, expr, caveats, uncertainty, scheme (distributions), tables."""
    return _transport().input_meta(handle)


def dataset(handle: str, table: str = "rows", *, arrow: bool = False):
    """A declared input as a polars DataFrame (or a pyarrow Table with arrow=True; needs pyarrow).

    Memory-mapped, zero-copy into Arrow. Tables: "rows" (time series: ts_ms, series_id, avg,
    min, max, count[, lo, hi]; distribution: ts_ms, series_id, bucket_lo, bucket_hi, count),
    "series" (series_id, labels as JSON), "columns" (distribution: ts_ms, series_id, n).

    `avg` (and min/max) may be NaN (a non-finite value was reported) or null (a bucket with
    samples but no value): filter both, e.g. `pl.col("avg").is_not_null() & pl.col("avg").is_finite()`."""
    t = _transport().read_table(handle, table)
    if not arrow:
        return t
    try:
        return t.to_arrow()
    except ImportError as e:
        raise TnError(
            "arrow=True needs pyarrow (the `analysis` extra); use the polars frame"
        ) from e


def _to_frame(data: Any, what: str):
    """`data` as a polars DataFrame: a polars frame as is; a pyarrow Table or RecordBatch, a
    pandas DataFrame, or anything else speaking the Arrow PyCapsule stream interface, converted.
    pyarrow and pandas are never imported here unless `data` is one of theirs."""
    import polars as pl

    if isinstance(data, pl.DataFrame):
        return data
    if isinstance(data, pl.LazyFrame):
        return data.collect()
    module = type(data).__module__
    try:
        if module.startswith("pandas"):
            return pl.from_pandas(data)
        if module.startswith("pyarrow"):
            out = pl.from_arrow(data, rechunk=False)
            if isinstance(out, pl.DataFrame):
                return out
        elif hasattr(data, "__arrow_c_stream__"):
            return pl.DataFrame(data)
    except (TypeError, ValueError, pl.exceptions.PolarsError) as e:
        raise TnError(f"{what}: cannot read {type(data).__name__} as a table: {e}") from e
    raise TnError(
        f"{what} must be a polars DataFrame, a pyarrow Table or a pandas DataFrame, got "
        f"{type(data).__name__}"
    )


def _next_name(tr: _FileTransport, prefix: str = "out") -> str:
    taken, i = tr.taken(), 1
    while f"{prefix}{i}" in taken:
        i += 1
    return f"{prefix}{i}"


def _claim(tr: _FileTransport, name: str | None, prefix: str = "out") -> str:
    if name is None:
        return _next_name(tr, prefix)
    fmt.check_name(name)
    if name in tr.taken():
        raise TnError(f"output {name!r} already exists in this run; pick another name")
    return name


def _dataset_meta(norm: dict, **extra: Any) -> dict:
    """The meta file of a dataset output: its normalized meta plus what tn adds."""
    return {**norm, "version": fmt.VERSION, "kind": "dataset", **extra}


def _output_tables(norm: dict, rows: Any, what: str, columns: Any = None) -> dict:
    """The output's tables as polars frames, checked against its meta and cast (tables.normalize_output)."""
    from telemetry_nerd.exchange.tables import normalize_output

    tables = {"rows": _to_frame(rows, what)}
    if columns is not None:
        tables["columns"] = _to_frame(columns, "columns")
    return normalize_output(norm, tables)


def put(data: Any, meta: Mapping | None = None, *, columns: Any = None, **kw: Any) -> str:
    """Store a time series or distribution result; returns the output name.

    meta (or keyword args): like (an input handle to inherit step/range/unit/scheme from),
    representation (bucket_agg | sample | distribution), step_ms, resolution_ms, start_ms,
    end_ms, unit, description, labels (string columns naming each series; else a series_id
    column from an input, else one series), caveats, parents (inputs it depends on; default
    all declared), and the evidence rule: uncertainty={"method", "level", "kind"} with lo/hi
    columns, or exact=True for exact counts. Without either the output is tagged no_uncertainty:
    uncertainty unknown (not zero), citable but flagged in any finding. Inputs with intervals
    must be propagated (maximalist, spec §5.3): say how in uncertainty["propagation"] ("delta
    method", "interval arithmetic", "Monte Carlo over input intervals"), else the output is
    tagged uncertainty_not_propagated; an input of unknown uncertainty tags it
    input_uncertainty_unknown (its interval is a lower bound). `columns`: a distribution's (ts_ms, n) table."""
    tr = _transport()
    m = {**(meta or {}), **kw}
    m["name"] = _claim(tr, m.get("name"))
    norm = fmt.normalize_output_meta(m, tr.inputs, tr.input_meta)
    tables = _output_tables(norm, data, "data", columns)
    tr.write_output(norm["name"], tables, _dataset_meta(norm))
    return norm["name"]


def put_fit(
    model: str,
    params: Mapping[str, Any],
    *,
    method: str,
    diagnostics: Mapping[str, Any],
    goodness: Mapping[str, Any] | None = None,
    level: float | None = None,
    prediction: Any = None,
    prediction_meta: Mapping | None = None,
    name: str | None = None,
    parents: list[str] | None = None,
    caveats: list[str] | None = None,
    start_ms: int | None = None,
    end_ms: int | None = None,
    propagation: str | None = None,
) -> str:
    """Store a fit as an `estimate` dataset; returns its output name.

    params: {name: {"value": v, "interval": [lo, hi]}} (or {"value": n, "exact": True} for
    integral quantities), the shape of an evidence statistic; params without either are kept,
    tagged no_uncertainty, and cited with uncertainty_unknown=true (flagged). diagnostics (assumption checks) are mandatory. prediction: an
    optional time series (put() rules; give lo/hi + prediction_meta["uncertainty"] for bands)
    stored as output "<name>_prediction" with the fit as a parent. The fit's time range is
    its parents' unless start_ms/end_ms are given. propagation: how the inputs' own intervals
    were carried into the parameter intervals (e.g. "weighted least squares on input
    intervals"); without it, inputs with intervals make the fit `uncertainty_not_propagated`."""
    tr = _transport()
    name = _claim(tr, name, "fit")
    fit = fmt.normalize_fit(
        {"model": model, "params": params, "method": method, "diagnostics": diagnostics,
         "goodness": goodness, "level": level, "propagation": propagation}
    )  # fmt: skip
    fit_meta = fmt.normalize_fit_meta(
        {"parents": parents, "caveats": caveats, "start_ms": start_ms, "end_ms": end_ms},
        tr.inputs,
        tr.input_meta,
    )
    # validate the whole prediction before anything is written
    pred: tuple[dict, dict] | None = None
    if prediction is not None:
        pmeta = {**(prediction_meta or {}), "name": _claim(tr, f"{name}_prediction")}
        pnorm = fmt.normalize_output_meta(pmeta, tr.inputs, tr.input_meta)
        pred = pnorm, _output_tables(pnorm, prediction, "prediction")
    meta = {
        "version": fmt.VERSION,
        "kind": "fit",
        "name": name,
        "representation": fmt.ESTIMATE,
        **fit_meta,
        "fit": fit,
    }
    tr.write_output(name, {}, meta)
    if pred is not None:
        pnorm, ptables = pred
        tr.write_output(pnorm["name"], ptables, _dataset_meta(pnorm, prediction_of=name))
    return name


def _table_handle(tr: _FileTransport, name: str) -> str:
    """A declared table input by handle (d7) or by its imported/put name (accidents)."""
    if name in tr.inputs:
        return name
    hits = [
        h for h in tr.inputs
        if (tr.input_meta(h).get("table") or {}).get("name") == name
    ]  # fmt: skip
    if len(hits) == 1:
        return hits[0]
    if hits:
        raise TnError(f"{', '.join(hits)} are all tables named {name!r}: pass the handle")
    raise fmt.undeclared_error(name, tr.inputs)


def table(name: str, *, arrow: bool = False):
    """A declared table input (an imported file, or a tn.put_table output) as a polars
    DataFrame (pyarrow Table with arrow=True), by handle ("d_06hbqgxgtpz0drqx") or by its name ("accidents").
    Its columns are as imported; tn.meta(handle)["table"] has the provenance (file, sha256,
    rows, columns, time_column)."""
    tr = _transport()
    handle = _table_handle(tr, name)
    if tr.input_meta(handle).get("representation") != fmt.TABLE:
        raise TnError(f"{handle} is not a table; read it with tn.dataset({handle!r})")
    return dataset(handle, arrow=arrow)


def put_table(
    data: Any,
    *,
    name: str | None = None,
    key: list[str] | str | None = None,
    intervals: Mapping[str, list[str]] | None = None,
    exact: list[str] | str | None = None,
    uncertainty: Mapping | None = None,
    description: str | None = None,
    parents: list[str] | None = None,
    caveats: list[str] | None = None,
    time_column: str | None = None,
) -> str:
    """Store a table (polars, pyarrow or pandas) as a table dataset, citable cell by cell; returns the
    output name (default tab1, tab2, ...). For results that are not time series: counts per
    group, ratios with intervals, a contingency table.

    key: the columns naming a row (e.g. ["road_type", "hour"]); each combination once.
    intervals: {value column: [lo column, hi column]} with uncertainty={"method", "level",
    "kind", "propagation"} saying how they were made. exact: integral columns that are exact
    counts (rows counted, not estimated). Any other value column has unknown uncertainty:
    citable with uncertainty_unknown=true, flagged. parents: the inputs it was computed from
    (default all declared). Limits: fmt.TABLE_MAX_ROWS rows, fmt.TABLE_MAX_COLUMNS columns."""
    tr = _transport()
    m = {
        "name": _claim(tr, name, "tab"), "key": key, "intervals": intervals, "exact": exact,
        "uncertainty": uncertainty, "description": description, "parents": parents,
        "caveats": caveats, "time_column": time_column,
    }  # fmt: skip
    norm = fmt.normalize_table_meta(m, tr.inputs, tr.input_meta)
    from telemetry_nerd.exchange.tables import check_table_output

    rows = check_table_output(norm, _to_frame(data, "data"))
    tr.write_output(
        norm["name"], {"rows": rows}, {**norm, "version": fmt.VERSION, "kind": fmt.TABLE}
    )
    return norm["name"]
