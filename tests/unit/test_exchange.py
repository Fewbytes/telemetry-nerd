"""Tier-2 data exchange through run directories: the kernel's `tn` and the ingest plan (b98.1/.2).

The daemon's half (export, the store, re-runs, GC) is the Rust daemon's (rust/tn-app/src/code.rs);
`tests.unit.run_dirs` writes run dirs in its layout and keeps planned outputs as datasets, so the
checks, lineage and uncertainty status that `exchange.plan.plan_ingest` computes are tested here.
"""

from __future__ import annotations

import importlib
import importlib.util
import json
import math
import subprocess
import sys

import polars as pl
import pyarrow as pa
import pytest

from telemetry_nerd import tn
from telemetry_nerd.exchange import fmt
from telemetry_nerd.model.series import BUCKET_SCHEMA
from tests.unit.run_dirs import STEP, Runs, outputs


@pytest.fixture
def runs(tmp_path):
    return Runs(tmp_path)


@pytest.fixture
def kernel(runs, monkeypatch):
    """prepare a run and point tn at it, like the kernel does."""

    def start(node: str, inputs: list[str]):
        run = runs.prepare(node, inputs)
        monkeypatch.setenv(fmt.ENV_RUN_DIR, str(run))
        return run

    return start


def _by_labels(stored) -> list[tuple]:
    series = stored.tables["series"]
    labels = dict(zip(series["series_id"].to_list(), series["labels"].to_list(), strict=True))
    return sorted(
        (labels[r.pop("series_id")], *r.values())
        for r in stored.tables["rows"].select(BUCKET_SCHEMA.names()).to_dicts()
    )  # (labels, ts_ms, avg, min, max, count)


def _one(plan: dict) -> dict:
    assert plan["issues"] == [], plan["issues"]
    (o,) = plan["outputs"]
    return o


def _status(o: dict) -> str | None:
    return next((c for c in o["caveats"] if c in fmt.UNCERTAINTY_STATUS), None)


# --- kernel side ---------------------------------------------------------------------------


def test_tn_inputs_meta_and_undeclared(runs, kernel):
    d, other = runs.put_ts(), runs.put_ts()
    kernel("n1", [d])
    assert tn.inputs == (d,)
    assert tn.meta(d)["unit"] == "s"
    with pytest.raises(tn.TnError, match=rf"'{other}' is not a declared input.*declared: {d}"):
        tn.dataset(other)
    with pytest.raises(tn.TnError, match="no table 'columns'"):
        tn.dataset(d, "columns")


def test_tn_without_run_dir(monkeypatch):
    monkeypatch.delenv(fmt.ENV_RUN_DIR, raising=False)
    with pytest.raises(tn.TnError, match="TN_RUN_DIR is not set"):
        tn.inputs  # noqa: B018


def test_dataset_is_memory_mapped_zero_copy(runs, kernel):
    d = runs.put_ts()
    kernel("n1", [d])
    before = pa.total_allocated_bytes()
    t = tn.dataset(d, arrow=True)
    assert pa.total_allocated_bytes() == before  # buffers live in the mapped file
    assert t.num_rows == 4 and t.column_names == BUCKET_SCHEMA.names()
    df = tn.dataset(d)
    assert isinstance(df, pl.DataFrame) and df["avg"].to_list() == [1.5, None, 3.0, 4.0]
    labels = tn.dataset(d, "series")
    assert labels["labels"].to_list() == ['{"pod":"a"}', '{"pod":"b"}']


def test_put_validates_meta_locally(runs, kernel):
    d = runs.put_ts()
    run = kernel("n1", [d])
    df = tn.dataset(d)
    with pytest.raises(tn.TnError, match="unknown meta keys"):
        tn.put(df, {"like": d, "ci": 0.95})
    with pytest.raises(tn.TnError, match="step_ms is required"):
        tn.put(df)
    with pytest.raises(tn.TnError, match="missing column 'lo'"):
        tn.put(df, like=d, uncertainty={"method": "bootstrap", "level": 0.95})
    with pytest.raises(tn.TnError, match="uncertainty.method is required"):
        tn.put(df, like=d, uncertainty={"level": 0.95})
    with pytest.raises(tn.TnError, match="unexpected column 'stderr'"):
        tn.put(df.with_columns(stderr=pl.lit(0.1)), like=d)
    with pytest.raises(tn.TnError, match="exact=True is only for integral"):
        tn.put(df, like=d, exact=True)
    with pytest.raises(tn.TnError, match="contradictory"):
        tn.put(df, like=d, exact=True, uncertainty={"method": "x"})
    with pytest.raises(tn.TnError, match="representation 'estimate' cannot be put.*put_fit"):
        tn.put(df, like=d, representation="estimate")
    with pytest.raises(tn.TnError, match="'d99' is not a declared input"):
        tn.put(df, like=d, parents=["d99"])
    with pytest.raises(tn.TnError, match="lo > hi"):
        tn.put(
            df.with_columns(lo=pl.col("avg") + 1, hi=pl.col("avg")),
            like=d, uncertainty={"method": "m"},
        )  # fmt: skip
    assert outputs(run) == []  # nothing written by failed puts


def test_put_writes_atomically_meta_last(runs, kernel, monkeypatch):
    d = runs.put_ts()
    run = kernel("n1", [d])
    name = tn.put(tn.dataset(d), like=d)
    assert name == "out1"
    names = sorted(p.name for p in outputs(run))
    assert names == ["out1.arrow", "out1.meta.json"]  # no temp files left
    meta = json.loads((run / "outputs" / "out1.meta.json").read_text())
    assert meta["rows"] == 4 and meta["files"] == {"rows": "out1.arrow"}

    # a writer dying mid-table leaves no committed output
    from telemetry_nerd.exchange import tables

    def boom(f):
        f.write(b"ARROW1 half")
        raise KeyboardInterrupt

    monkeypatch.setattr(
        tables, "write_atomic", lambda path, write, mode="wb": fmt.write_atomic(path, boom)
    )
    with pytest.raises(KeyboardInterrupt):
        tn.put(tn.dataset(d), like=d, name="crashy")
    assert not (run / "outputs" / "crashy.meta.json").exists()
    assert not (run / "outputs" / "crashy.arrow").exists()


def test_tn_import_is_light():
    code = (
        "import sys, telemetry_nerd.tn; "
        "heavy = {'polars', 'pyarrow', 'duckdb', 'numpy', 'pydantic'} & set(sys.modules); "
        "assert not heavy, heavy"
    )
    subprocess.run([sys.executable, "-c", code], check=True)


# --- round trips through the ingest plan ---------------------------------------------------


def test_time_series_round_trip_keeps_schema_and_meta(runs, kernel):
    d = runs.put_ts()
    kernel("n7", [d])
    tn.put(tn.dataset(d), like=d, caveats=["smoothed"], description="identity")
    plan = runs.ingest("n7")
    o = _one(plan)
    assert o["name"] == "out1" and o["parents"] == [d] and _status(o) == "no_uncertainty"
    a, lin = o["args"], o["args"]["lineage"]
    assert (a["step_ms"], a["resolution_ms"], a["rng"]) == (STEP, 15_000, [0, 2 * STEP])
    assert a["source"] == "vm" and a["expr"] == "code:n7/out1" and lin["unit"] == "s"
    assert lin["producer"] == {
        "kind": "code", "node": "n7", "output": "out1", "description": "identity",
    }  # fmt: skip
    assert o["caveats"] == ["partial", "smoothed", "no_uncertainty"]
    assert lin["uncertainty"] is None
    # values intact; series renamed to derived identity but labels kept
    src, got = runs.datasets[d], runs.datasets[plan["stored"]["out1"]]
    assert _by_labels(got) == _by_labels(src)
    assert set(got.tables["series"]["series_id"].to_list()).isdisjoint(
        src.tables["series"]["series_id"].to_list()
    )


def test_interval_round_trip(runs, kernel):
    d = runs.put_ts()
    kernel("n1", [d])
    df = tn.dataset(d).filter(pl.col("avg").is_not_null())
    out = df.with_columns(lo=pl.col("avg") * 0.9, hi=pl.col("avg") * 1.1)
    u = {"method": "bootstrap percentile", "level": 0.95}
    tn.put(out, like=d, uncertainty=u)
    plan = runs.ingest("n1")
    o = _one(plan)
    assert _status(o) is None and "no_uncertainty" not in o["caveats"]
    assert o["args"]["lineage"]["uncertainty"] == {**u, "kind": "confidence"}
    first = runs.datasets[plan["stored"]["out1"]]
    assert sorted(first.tables["rows"]["lo"].to_list()) == pytest.approx([1.35, 2.7, 3.6])

    # the interval travels on: export it again, lo/hi come back
    kernel("n2", [first.meta.id])
    again = tn.dataset(first.meta.id)
    assert {"lo", "hi"} <= set(again.columns)
    assert tn.meta(first.meta.id)["uncertainty"]["method"] == "bootstrap percentile"
    tn.put(again, like=first.meta.id, uncertainty=u)
    second = runs.datasets[runs.ingest("n2")["stored"]["out1"]]
    assert sorted(second.tables["rows"]["hi"].to_list()) == pytest.approx(
        sorted(first.tables["rows"]["hi"].to_list())
    )


def test_exact_and_label_columns(runs, kernel):
    d = runs.put_ts()
    kernel("n1", [d])
    out = pl.DataFrame({"ts_ms": [STEP, STEP], "avg": [3, 5], "svc": ["a", "b"]})
    tn.put(out, step_ms=STEP, labels=["svc"], exact=True, unit="1")
    plan = runs.ingest("n1")
    o = _one(plan)
    assert o["args"]["lineage"]["uncertainty"] == {"exact": True} and _status(o) is None
    assert o["args"]["rng"] == [0, STEP]  # range from the data
    got = runs.datasets[plan["stored"]["out1"]]
    assert sorted(got.tables["series"]["labels"].to_list()) == ['{"svc":"a"}', '{"svc":"b"}']
    assert got.tables["rows"]["min"].null_count() == 2  # not given: unknown, never invented


def test_put_takes_pyarrow_and_pandas_tables(runs, kernel):
    """Tier-2 code may hold pyarrow or pandas data (the `analysis` extra): tn converts it to
    polars; the daemon itself never needs either."""
    d = runs.put_ts()
    kernel("n1", [d])
    cols = {"ts_ms": [STEP, 2 * STEP], "avg": [3.0, 5.0]}
    tn.put(pa.table(cols), step_ms=STEP, unit="1", name="arrow")
    tn.put(pa.table(cols).to_batches()[0], step_ms=STEP, unit="1", name="batch")
    tn.put_table(pa.table({"g": ["a", "b"], "n": [3, 5]}), key=["g"], exact=["n"])
    tn.put(tn.dataset(d, arrow=True), like=d, name="roundtrip")
    pd = importlib.import_module("pandas") if importlib.util.find_spec("pandas") else None
    if pd is not None:  # the analysis extra's (statsmodels pulls it in)
        tn.put(pd.DataFrame(cols), step_ms=STEP, unit="1", name="pandas")
    with pytest.raises(tn.TnError, match="must be a polars DataFrame, a pyarrow Table"):
        tn.put([1, 2], step_ms=STEP)
    plan = runs.ingest("n1")
    assert plan["issues"] == []
    names = {o["name"] for o in plan["outputs"]}
    assert {"arrow", "batch", "roundtrip", "tab1"} | ({"pandas"} if pd else set()) == names
    for name in {"arrow", "batch", "pandas"} & names:
        assert runs.datasets[plan["stored"][name]].tables["rows"]["avg"].to_list() == [3.0, 5.0]


def test_distribution_round_trip(runs, kernel):
    d = runs.put_dist()
    kernel("n1", [d])
    assert tn.meta(d)["scheme"]["kind"] == "classic"
    rows, cols = tn.dataset(d), tn.dataset(d, "columns")
    tn.put(rows, like=d, columns=cols, exact=True)
    plan = runs.ingest("n1")
    o = _one(plan)
    src, got = runs.datasets[d], runs.datasets[plan["stored"]["out1"]]
    assert o["op"] == "put_distribution" and o["representation"] == "distribution"
    assert o["args"]["scheme"]["kind"] == "classic"
    assert o["args"]["scheme"]["edges"] == src.meta.scheme["edges"]
    assert o["args"]["n_min"] == 20 and o["args"]["lineage"]["uncertainty"] == {"exact": True}
    keep = ["ts_ms", "bucket_lo", "bucket_hi", "count"]
    assert got.tables["rows"].select(keep).equals(src.tables["rows"].select(keep))
    assert (
        got.tables["columns"]
        .select(["ts_ms", "n"])
        .equals(src.tables["columns"].select(["ts_ms", "n"]))
    )
    assert got.tables["rows"]["bucket_lo"][0] == -math.inf


def test_distribution_refuses_interval_and_fractional_exact(runs, kernel):
    d = runs.put_dist()
    kernel("n1", [d])
    with pytest.raises(tn.TnError, match="distribution has no lo/hi"):
        tn.put(tn.dataset(d), like=d, uncertainty={"method": "m"})
    frac = tn.dataset(d).with_columns(pl.col("count") * 0.5)
    with pytest.raises(tn.TnError, match="integral counts"):
        tn.put(frac, like=d, exact=True)


def test_fit_with_prediction(runs, kernel):
    d = runs.put_ts()
    kernel("n1", [d])
    pred = pl.DataFrame(
        {"ts_ms": [STEP, 2 * STEP], "avg": [1.0, 2.0], "lo": [0.5, 1.0], "hi": [1.5, 3.0]}
    )
    name = tn.put_fit(
        "linear",
        {"slope": {"value": 2.1, "interval": [1.8, 2.4]}, "intercept": 0.3},
        method="OLS, HC3",
        level=0.95,
        diagnostics={"durbin_watson": 1.9},
        goodness={"r2": 0.93},
        prediction=pred,
        prediction_meta={
            "like": d,
            "uncertainty": {"method": "OLS", "level": 0.95, "kind": "prediction"},
        },
    )
    assert name == "fit1"
    plan = runs.ingest("n1")
    assert plan["issues"] == []
    fit, prediction = (o for o in plan["outputs"] if o["name"] in ("fit1", "fit1_prediction"))
    fl = fit["args"]["lineage"]
    assert fit["representation"] == "estimate" and fit["parents"] == [d]
    assert fl["fit"]["params"]["slope"] == {"value": 2.1, "interval": [1.8, 2.4], "exact": False}
    assert fl["fit"]["params_without_uncertainty"] == ["intercept"]
    assert fit["args"]["rng"] == [0, 2 * STEP]
    # fits come first; the prediction's parent fit is the fit's stored id
    assert prediction["parents"] == [plan["stored"]["fit1"], d]
    assert prediction["args"]["lineage"]["parents"] == ["@fit1", d]
    assert prediction["args"]["lineage"]["uncertainty"]["kind"] == "prediction"
    # the band and the fit are one computation: no propagation to declare; but the intercept's
    # error is unknown, so the band is a lower bound (spec §5.3)
    assert _status(prediction) == "input_uncertainty_unknown"


def test_fit_needs_diagnostics(runs, kernel):
    d = runs.put_ts()
    kernel("n1", [d])
    with pytest.raises(tn.TnError, match="diagnostics are mandatory"):
        tn.put_fit(
            "linear", {"slope": {"value": 1.0, "interval": [0, 2]}}, method="OLS", diagnostics={}
        )


# --- failure modes -------------------------------------------------------------------------


def test_partial_and_corrupt_outputs_are_not_ingested(runs, kernel):
    d = runs.put_ts()
    run = kernel("n1", [d])
    tn.put(tn.dataset(d), like=d, name="good")
    tn.put(tn.dataset(d), like=d, name="short")
    out = run / "outputs"
    (out / ".tmp-x.arrow.abc").write_bytes(b"ARROW1")  # a writer that died
    (out / "orphan.arrow").write_bytes((out / "good.arrow").read_bytes())  # meta never written
    data = (out / "short.arrow").read_bytes()
    (out / "short.arrow").write_bytes(data[: len(data) // 2])  # truncated behind tn's back
    plan = runs.ingest("n1")
    assert [o["name"] for o in plan["outputs"]] == ["good"]
    assert sorted((i["name"], i["code"]) for i in plan["issues"]) == [
        (".tmp-x.arrow.abc", "partial_write"),
        ("orphan", "uncommitted"),
        ("short", "corrupt"),
    ]


def test_ingest_validates_independently_of_tn(runs, kernel):
    d = runs.put_ts()
    run = kernel("n1", [d])
    tn.put(tn.dataset(d), like=d)
    mpath = run / "outputs" / "out1.meta.json"
    meta = json.loads(mpath.read_text())
    meta["exact"] = True  # hand-edited: avg is fractional
    mpath.write_text(json.dumps(meta))
    plan = runs.ingest("n1")
    assert plan["outputs"] == [] and "integral" in plan["issues"][0]["message"]


def test_passthrough_series_id_must_come_from_an_input(runs, kernel):
    d = runs.put_ts()
    kernel("n1", [d])
    tn.put(tn.dataset(d).with_columns(series_id=pl.lit("zzz")).unique(["ts_ms"]), like=d)
    plan = runs.ingest("n1")
    assert "not a series of any declared input" in plan["issues"][0]["message"]


def test_a_run_dir_of_another_node_is_refused(runs, kernel):
    d = runs.put_ts()
    kernel("n1", [d])
    from telemetry_nerd.exchange.plan import plan_ingest

    with pytest.raises(ValueError, match="is not code node n2's"):
        plan_ingest(runs.run_dir("n1"), "n2")


# --- uncertainty status: maximalist propagation (spec §5.3, dl7) ----------------------------

CI = {"method": "moving-block bootstrap, block=2", "level": 0.95}


def _ci(df: pl.DataFrame) -> pl.DataFrame:
    df = df.filter(pl.col("avg").is_not_null())
    return df.with_columns(lo=pl.col("avg") * 0.9, hi=pl.col("avg") * 1.1)


def _child(runs, kernel, node: str, parent: str, **put) -> tuple[str, tuple[str, ...]]:
    """Run `node` over `parent`, put one output (put kwargs), return its id and caveats."""
    kernel(node, [parent])
    df = tn.dataset(parent).drop(["lo", "hi"], strict=False)
    if put.get("exact"):  # e.g. a count per bucket: integral
        df = df.with_columns(pl.col("avg").round())
    tn.put(_ci(df) if "uncertainty" in put else df.filter(pl.col("avg").is_not_null()),
           like=parent, **put)  # fmt: skip
    plan = runs.ingest(node)
    o = _one(plan)
    return plan["stored"][o["name"]], tuple(o["caveats"])


def test_status_is_recomputed_not_inherited(runs, kernel):
    d = runs.put_ts()
    bare, cav = _child(runs, kernel, "n1", d)
    assert cav == ("partial", "no_uncertainty")
    # dl7's case: a bootstrap CI over a point-estimate output is not 'no_uncertainty' (the
    # parent's tag describes the parent), but its interval excludes the parent's unknown error
    boot, cav = _child(runs, kernel, "n2", bare, uncertainty=CI)
    assert cav == ("partial", "input_uncertainty_unknown")
    # a declared propagation cannot clear an unknown input: unknown cannot be propagated
    _, cav = _child(runs, kernel, "n3", bare, uncertainty={**CI, "propagation": "delta method"})
    assert "input_uncertainty_unknown" in cav
    # nor can exactness hide it
    _, cav = _child(runs, kernel, "n4", bare, exact=True)
    assert cav == ("partial", "input_uncertainty_unknown")
    # a lower-bound input is not clean either: its child is input_uncertainty_unknown
    _, cav = _child(runs, kernel, "n5", boot, uncertainty=CI)
    assert cav == ("partial", "input_uncertainty_unknown")
    # nothing declared: just unknown, never stacked with a parent's status
    _, cav = _child(runs, kernel, "n6", boot)
    assert cav == ("partial", "no_uncertainty")


def test_interval_inputs_must_be_propagated(runs, kernel):
    d = runs.put_ts()
    ci, cav = _child(runs, kernel, "n1", d, uncertainty=CI)
    assert "uncertainty_not_propagated" not in cav  # source data: nothing to propagate
    _, cav = _child(runs, kernel, "n2", ci, uncertainty=CI)
    assert cav == ("partial", "uncertainty_not_propagated")  # a narrower interval: lower bound
    prop = {**CI, "propagation": "Monte Carlo over input intervals"}
    out, cav = _child(runs, kernel, "n3", ci, uncertainty=prop)
    assert cav == ("partial",)
    assert runs.datasets[out].meta.uncertainty["propagation"] == "Monte Carlo over input intervals"
    _, cav = _child(runs, kernel, "n4", ci, exact=True)  # exact asserts no error at all
    assert cav == ("partial",)


def test_unused_unknown_input_can_be_dropped_from_lineage(runs, kernel):
    d = runs.put_ts()
    bare, _ = _child(runs, kernel, "n1", d)
    kernel("n2", [d, bare])
    tn.put(_ci(tn.dataset(d)), like=d, uncertainty=CI, parents=[d])
    assert _status(_one(runs.ingest("n2"))) is None


def test_propagation_must_name_a_method(runs, kernel):
    d = runs.put_ts()
    kernel("n1", [d])
    with pytest.raises(tn.TnError, match="propagation names how"):
        tn.put(_ci(tn.dataset(d)), like=d, uncertainty={**CI, "propagation": " "})


def test_fit_status_over_inputs(runs, kernel):
    d = runs.put_ts()
    ci, _ = _child(runs, kernel, "n1", d, uncertainty=CI)
    slope = {"slope": {"value": 2.0, "interval": [1.5, 2.5]}}

    def fit(node, **kw):
        kernel(node, [ci])
        tn.put_fit("linear", kw.pop("params", slope), method="OLS", diagnostics={"dw": 2}, **kw)
        return tuple(_one(runs.ingest(node))["caveats"])

    assert fit("n2") == ("partial", "uncertainty_not_propagated")
    # a prediction of a clean fit is clean (the fit's intervals are not an input to propagate)
    kernel("n5", [d])
    pred = pl.DataFrame({"ts_ms": [STEP], "avg": [1.0], "lo": [0.5], "hi": [1.5]})
    tn.put_fit("linear", slope, method="OLS", diagnostics={"dw": 2}, prediction=pred,
               prediction_meta={"like": d, "uncertainty": {**CI, "kind": "prediction"}})  # fmt: skip
    assert [_status(o) for o in runs.ingest("n5")["outputs"]] == [None, None]
    assert fit("n3", propagation="weighted least squares on input intervals") == ("partial",)
    # a parameter without an interval is no_uncertainty on its own, beside the inputs' status
    cav = fit("n4", params={**slope, "icept": 0.3})
    assert set(cav) == {"partial", "no_uncertainty", "uncertainty_not_propagated"}
