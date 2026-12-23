"""Imported tables (bead p38i): table_import stores a file with provenance, run_code reads it
(tn.table), tn.put_table puts a grouped aggregate back, and a finding cites a cell of it, scoped
to the table, never to a telemetry source.

Code runs without a kernel, as in test_code_outputs: prepare a run dir, call `tn`, ingest."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path

import numpy as np
import polars as pl
import pyarrow as pa
import pyarrow.parquet as pq
import pytest

from telemetry_nerd import tn
from telemetry_nerd.core import tables
from telemetry_nerd.core.tables import TableImportError
from telemetry_nerd.exchange import fmt
from telemetry_nerd.exchange.run import RunExchange, runs_root
from telemetry_nerd.mcp.server import build_mcp
from telemetry_nerd.workspace.models import FindingIn, Scope, StatisticRef, TimeSpan

from .fakes import NOW, make_service
from .test_mcp import call, text_of

ROWS = 50_000


@pytest.fixture
def svc(tmp_path):
    return make_service(tmp_path)


@pytest.fixture
def run(svc, tmp_path, monkeypatch):
    """run(node, inputs, body) -> {output name: dataset id}: body writes outputs through tn."""
    rx = RunExchange(svc.datasets, runs_root(tmp_path), unit_of=lambda m: m.unit)

    def go(node: str, inputs: list[str], body) -> dict[str, str]:
        monkeypatch.setenv(fmt.ENV_RUN_DIR, str(rx.prepare_run(node, inputs)))
        body()
        res = rx.ingest_run(node, succeeded=True)
        assert res.issues == []
        return {i.name: i.dataset_id for i in res.datasets}

    return go


def _accidents(n: int = ROWS, cols: int = 70) -> pa.Table:
    rng = np.random.default_rng(3)
    data = {
        "road_type": rng.choice(["urban", "rural", "highway"], n),
        "severity": rng.choice(["light", "severe", "fatal"], n, p=[0.8, 0.17, 0.03]),
        "year": rng.integers(2019, 2024, n),
        "when": pa.array(
            (1_546_300_800_000 + rng.integers(0, 5 * 365 * 86_400_000, n)).astype("int64"),
            pa.int64(),
        ).cast(pa.timestamp("ms", "UTC")),
    }
    for i in range(cols - len(data)):
        data[f"x{i}"] = rng.normal(size=n)
    return pa.table(data)


def _parquet(tmp_path, table: pa.Table, name: str = "accidents.parquet") -> str:
    path = tmp_path / name
    pq.write_table(table, path)
    return str(path)


def _table_scope(hint: dict) -> Scope:
    from telemetry_nerd.model.time import parse_time

    return Scope(
        source=hint["source"], selector=hint["selector"], step=hint["step"],
        aggregation="share of severe or fatal per road type",
        time_range=TimeSpan(start_ms=parse_time(hint["start"], NOW),
                            end_ms=parse_time(hint["end"], NOW)),
    )  # fmt: skip


# --- import ---------------------------------------------------------------------------------


def test_import_parquet_stores_rows_with_provenance(svc, tmp_path):
    path = _parquet(tmp_path, _accidents())
    out = svc.import_table("accidents", path=path, time_column="when")
    meta = svc.datasets.meta(out["dataset"])
    assert meta.representation == "table" and meta.source == "table"
    assert meta.expr == "table:accidents" and meta.code_node is None
    assert out["rows"] == ROWS and len(out["columns"]) == 70
    origin = out["origin"]
    assert origin["sha256"] == hashlib.sha256(Path(path).read_bytes()).hexdigest()
    assert origin["resolved"] == os.path.realpath(path) and origin["format"] == "parquet"
    assert out["time_range"][0].startswith("2019-01-01")
    assert out["scope"]["source"] == "table" and out["scope"]["selector"] == "accidents"
    _, rows = svc.datasets.get_table(meta.id)
    assert rows.num_rows == ROWS and rows.column_names[:3] == ["road_type", "severity", "year"]
    # the same content again is the same dataset; other content under the name is a new one
    again = svc.import_table("accidents", path=path, time_column="when")
    assert again["dataset"] == meta.id and again["reused"]
    other = svc.import_table("accidents", path=_parquet(tmp_path, _accidents(10), "b.parquet"))
    assert other["dataset"] != meta.id and other["same_name"] == [meta.id]
    # a table is not a time series: the ops that read series refuse it, naming tn.table
    with pytest.raises(ValueError, match="tn.table"):
        svc.datasets.get(meta.id)


def test_import_csv_file_and_text(svc, tmp_path):
    p = tmp_path / "t.csv"
    p.write_text("\ufeffgroup,n,when\na,3,2024-01-01T00:00:00Z\nb,5,2024-01-02T00:00:00Z\n")
    out = svc.import_table("small", path=str(p), time_column="when")
    assert out["rows"] == 2 and out["columns"][0] == "group: string"
    assert out["time_range"] == ["2024-01-01T00:00:00+00:00", "2024-01-02T00:00:00+00:00"]
    semi = svc.import_table("semi", csv="a;b\n1;2\n", delimiter=";")
    assert semi["columns"] == ["a: int64", "b: int64"] and semi["origin"]["kind"] == "csv_text"


@pytest.mark.parametrize(
    ("kw", "code"),
    [
        ({"path": "relative/t.csv"}, "bad_path"),
        ({"path": "/no/such/file.csv"}, "not_found"),
        ({"path": "/etc/hostname"}, "unsupported_format"),
        ({"path": "/dev/null"}, "unsupported_format"),
        ({}, "bad_path"),
        ({"csv": "a\n1\n", "path": "/x.csv"}, "bad_path"),
        ({"csv": "a,a\n1,2\n"}, "bad_table"),
        ({"csv": "a\n1\n", "time_column": "nope"}, "bad_time_column"),
        ({"csv": "a\nmonday\n", "time_column": "a"}, "bad_time_column"),
        ({"csv": "x" * (tables.MAX_CSV_TEXT_BYTES + 1)}, "over_limit"),
    ],
)
def test_import_refusals_are_named(svc, kw, code):
    with pytest.raises(TableImportError, match=f"^{code}: "):
        svc.import_table("t", **kw)


def test_import_refuses_a_directory_a_bad_name_and_a_big_file(svc, tmp_path, monkeypatch):
    d = tmp_path / "dir.csv"
    d.mkdir()
    with pytest.raises(TableImportError, match="^bad_path: .*not a regular file"):
        svc.import_table("t", path=str(d))
    with pytest.raises(TableImportError, match="^bad_name: "):
        svc.import_table("Bad Name", csv="a\n1\n")
    big = tmp_path / "big.csv"
    big.write_text("a\n" + "1\n" * 100)
    monkeypatch.setattr(tables, "MAX_FILE_BYTES", 50)
    with pytest.raises(TableImportError, match="^over_limit: .*MiB"):
        svc.import_table("t", path=str(big))
    monkeypatch.setattr(fmt, "TABLE_MAX_ROWS", 10)
    with pytest.raises(TableImportError, match="^over_limit: .*rows"):
        svc.import_table("t", csv="a\n" + "1\n" * 11)


def test_import_reads_the_link_target_judged_by_its_own_name(svc, tmp_path):
    secret = tmp_path / "id_rsa"
    secret.write_text("not,a\ntable,!\n")
    (tmp_path / "data.csv").symlink_to(secret)
    with pytest.raises(TableImportError, match="^unsupported_format: .*id_rsa"):
        svc.import_table("t", path=str(tmp_path / "data.csv"))
    real = tmp_path / "real.csv"
    real.write_text("a\n1\n")
    (tmp_path / "alias.csv").symlink_to(real)
    out = svc.import_table("t", path=str(tmp_path / "alias.csv"))
    assert out["origin"]["resolved"] == str(real.resolve())


# --- run_code, put_table, finding ---------------------------------------------------------


def _shares(t: pl.DataFrame) -> pl.DataFrame:
    g = (
        t.group_by("road_type")
        .agg(n=pl.len(), severe=(pl.col("severity") != "light").sum())
        .sort("road_type")
    )
    p = g["severe"] / g["n"]
    z = 1.96
    centre = (p + z * z / (2 * g["n"])) / (1 + z * z / g["n"])
    half = z * np.sqrt(p * (1 - p) / g["n"] + z * z / (4 * g["n"] ** 2)) / (1 + z * z / g["n"])
    return g.with_columns(share=p, lo=centre - half, hi=centre + half)


def test_run_code_reads_the_table_and_a_finding_cites_the_grouped_aggregate(svc, tmp_path, run):
    imp = svc.import_table("accidents", path=_parquet(tmp_path, _accidents()), time_column="when")
    d = imp["dataset"]
    seen = {}

    def body():
        t = tn.table("accidents")  # by name, among the declared inputs
        seen["height"] = t.height
        seen["meta"] = tn.meta(d)["table"]["origin"]["sha256"]
        tn.put_table(
            _shares(t), name="by_road", key=["road_type"], exact=["n", "severe"],
            intervals={"share": ["lo", "hi"]},
            uncertainty={"method": "Wilson score", "level": 0.95},
            description="share of severe or fatal accidents per road type",
        )  # fmt: skip

    out = run("c1", [d], body)
    assert seen == {"height": ROWS, "meta": imp["origin"]["sha256"]}
    meta = svc.datasets.meta(out["by_road"])
    assert meta.representation == "table" and meta.parents == [d]
    assert meta.source == "table"  # computed from a table alone: still about the table
    assert meta.table["key"] == ["road_type"] and "no_uncertainty" not in meta.source_caveats
    _, rows = svc.datasets.get_table(meta.id)
    row = rows.to_pylist()[1]
    summary = tables.summary(meta, rows, preview=True)
    assert len(summary["preview"]) == 3 and summary["cite"]["params"]["row"]["road_type"]

    def stat(**kw) -> StatisticRef:
        base = {"kind": "statistic", "dataset": meta.id, "name": "share", "value": row["share"],
                "interval": (row["lo"], row["hi"]), "method": "Wilson score",
                "params": {"row": {"road_type": row["road_type"]}}}  # fmt: skip
        return StatisticRef.model_validate({**base, **kw})

    scope = _table_scope(tables.scope_hint(meta))
    f = svc.ws.finding_create(
        FindingIn(claim=f"{row['road_type']} accidents are severe at {row['share']:.3f}",
                  scope=scope, evidence=[stat()]),
        "claude",
    )  # fmt: skip
    assert f.evidence_flags == []
    # cited as stored, rounded to what was written: accepted
    rounded = stat(
        value=round(row["share"], 4), interval=(round(row["lo"], 4), round(row["hi"], 4))
    )
    svc.ws.finding_create(FindingIn(claim="rounded", scope=scope, evidence=[rounded]), "claude")
    n = StatisticRef.model_validate({
        "kind": "statistic", "dataset": meta.id, "name": "n", "value": row["n"], "exact": True,
        "method": "count", "params": {"row": {"road_type": row["road_type"]}},
    })  # fmt: skip
    svc.ws.finding_create(FindingIn(claim="count", scope=scope, evidence=[n]), "claude")
    # fabrication is refused: a value, an interval, a row or a column not as stored
    for bad, why in (
        (stat(value=row["share"] + 0.01), "cite it as stored"),
        (stat(interval=(0.0, 1.0)), "interval"),
        (stat(params={"row": {"road_type": "moon"}}), "matches 0 rows"),
        (stat(params={}), "params.row"),
        (stat(name="nope"), "no column"),
        (stat(interval=None, uncertainty_unknown=True), "interval"),
    ):
        with pytest.raises(ValueError, match=why):
            svc.ws.finding_create(FindingIn(claim="x", scope=scope, evidence=[bad]), "claude")
    # imported data is evidence about itself: a telemetry source scope is refused
    telemetry = scope.model_copy(update={"source": "default", "selector": "up"})
    with pytest.raises(ValueError, match="imported_data_scope"):
        svc.ws.finding_create(FindingIn(claim="x", scope=telemetry, evidence=[stat()]), "claude")


async def test_table_scope_takes_only_table_evidence(svc, run):
    q = await svc.query("up", start="now-2h", end="now", step="1m")
    imp = svc.import_table("t", csv="g,n\na,3\nb,5\n")
    hint = tables.scope_hint(svc.datasets.meta(imp["dataset"]))
    cell = StatisticRef.model_validate({
        "kind": "statistic", "dataset": imp["dataset"], "name": "n", "value": 3,
        "uncertainty_unknown": True, "method": "as recorded", "params": {"row": {"g": "a"}},
    })  # fmt: skip
    f = svc.ws.finding_create(
        FindingIn(claim="a has 3", scope=_table_scope(hint), evidence=[cell]), "claude"
    )
    assert [e.flag for e in f.evidence_flags] == ["uncertainty_unknown"]
    out = run("c1", [q["dataset"]], lambda: tn.put_fit(
        "mean", {"m": {"value": 1.0, "interval": [0.5, 1.5]}}, method="t", diagnostics={"n": 3}
    ))  # fmt: skip
    fit = StatisticRef.model_validate({
        "kind": "statistic", "dataset": out["fit1"], "name": "m", "value": 1.0,
        "interval": (0.5, 1.5), "method": "t",
    })  # fmt: skip
    with pytest.raises(ValueError, match="imported_data_scope: .*telemetry source"):
        svc.ws.finding_create(
            FindingIn(claim="a has 3", scope=_table_scope(hint), evidence=[cell, fit]), "claude"
        )


async def test_a_table_anywhere_in_the_lineage_makes_an_output_table_data(svc, run):
    """nc0n: an output computed from a table and telemetry together is table data (source
    "table", scoped to the table): imported data is evidence about itself, whatever it was
    combined with. An output whose parents hold no table keeps the telemetry source."""
    from telemetry_nerd.workspace.models import CodeOutput

    q = await svc.query("up", start="now-2h", end="now", step="1m")
    tel = q["dataset"]
    imp = svc.import_table("t", csv="g,n\na,3\nb,5\n")
    tab = imp["dataset"]

    def body():
        mean = float(tn.dataset(tel)["avg"].mean())
        t = tn.table("t")
        tn.put_table(t.with_columns(per_up=pl.col("n") / mean), name="mixed", key=["g"])
        tn.put_fit("ratio", {"r": {"value": 1.0, "interval": [0.5, 1.5]}}, method="t",
                   diagnostics={"n": 2}, name="mixed_fit")  # fmt: skip
        tn.put(tn.dataset(tel), {"like": tel, "name": "mixed_series", "parents": [tel, tab]})
        tn.put(tn.dataset(tel), {"like": tel, "name": "telemetry_only", "parents": [tel]})

    out = run("c1", [tel, tab], body)
    tel_source = svc.datasets.meta(tel).source
    assert tel_source != "table"
    sources = {k: svc.datasets.meta(v).source for k, v in out.items()}
    assert sources == {
        "mixed": "table", "mixed_fit": "table", "mixed_series": "table",
        "telemetry_only": tel_source,
    }  # fmt: skip
    # one level further down the lineage: computed from the mixed output, still the table's
    deeper = run("c2", [out["mixed_fit"], tel], lambda: tn.put_fit(
        "again", {"r": {"value": 1.0, "interval": [0.5, 1.5]}}, method="t", diagnostics={"n": 2}
    ))  # fmt: skip
    assert svc.datasets.meta(deeper["fit1"]).source == "table"
    # the run's answer gives the table scope for a non-table output with a table in its lineage
    series = svc.datasets.meta(out["mixed_series"])
    summ = svc.code.output_summary(
        CodeOutput(name="mixed_series", dataset=series.id, representation=series.representation,
                   rows=0)
    )  # fmt: skip
    assert summ["source"] == "table" and summ["scope"]["source"] == "table"
    plain = svc.datasets.meta(out["telemetry_only"])
    assert "scope" not in svc.code.output_summary(
        CodeOutput(name="telemetry_only", dataset=plain.id, representation=plain.representation,
                   rows=0)
    )  # fmt: skip

    fit = StatisticRef.model_validate({
        "kind": "statistic", "dataset": out["mixed_fit"], "name": "r", "value": 1.0,
        "interval": (0.5, 1.5), "method": "t",
    })  # fmt: skip
    scope = _table_scope(tables.scope_hint(svc.datasets.meta(out["mixed_fit"])))
    svc.ws.finding_create(FindingIn(claim="r is 1", scope=scope, evidence=[fit]), "claude")
    # the plot-mode rule: never cited as evidence about the telemetry source ...
    telemetry = scope.model_copy(update={"source": tel_source, "selector": "up"})
    with pytest.raises(ValueError, match="imported_data_scope: .*imported table"):
        svc.ws.finding_create(FindingIn(claim="x", scope=telemetry, evidence=[fit]), "claude")
    # ... nor beside telemetry evidence
    tel_fit = run("c3", [tel], lambda: tn.put_fit(
        "m", {"m": {"value": 1.0, "interval": [0.5, 1.5]}}, method="t", diagnostics={"n": 3}
    ))["fit1"]  # fmt: skip
    assert svc.datasets.meta(tel_fit).source == tel_source
    other = StatisticRef.model_validate({
        "kind": "statistic", "dataset": tel_fit, "name": "m", "value": 1.0,
        "interval": (0.5, 1.5), "method": "t",
    })  # fmt: skip
    for sc in (scope, telemetry):
        with pytest.raises(ValueError, match="imported_data_scope"):
            svc.ws.finding_create(FindingIn(claim="x", scope=sc, evidence=[fit, other]), "claude")


def test_put_table_refusals(svc, run):
    imp = svc.import_table("t", csv="g,n\na,3\nb,5\n")
    d = imp["dataset"]

    def put(**kw):
        def body():
            tn.put_table(tn.table(d), **kw)

        return body

    for kw, why in (
        ({"key": ["nope"]}, "key column 'nope'"),
        ({"intervals": {"n": ["lo", "hi"]}}, "uncertainty"),
        ({"exact": ["g"]}, "integral counts"),
        ({"exact": ["n"], "intervals": {"n": ["n", "n"]}, "uncertainty": {"method": "x"}},
         "both exact"),
    ):  # fmt: skip
        with pytest.raises(fmt.ExchangeError, match=why):
            run("c1", [d], put(**kw))
    with pytest.raises(fmt.ExchangeError, match="duplicate"):
        run("c2", [d], lambda: tn.put_table(pl.DataFrame({"g": ["a", "a"]}), key=["g"]))
    with pytest.raises(fmt.ExchangeError, match="not a declared input"):
        run("c3", [], lambda: tn.table("t"))


def test_delete_drops_the_table_storage(svc):
    imp = svc.import_table("t", csv="g,n\na,3\n")
    assert svc.datasets.delete([imp["dataset"]]) == 1
    tables_left = svc.datasets._con.sql("SELECT table_name FROM information_schema.tables")
    assert not [r for (r,) in tables_left.fetchall() if r.startswith("tbl_")]


# --- MCP ------------------------------------------------------------------------------------


async def test_mcp_table_import_and_plot_from_table(tmp_path, run):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    p = tmp_path / "t.csv"
    p.write_text("road,n\nurban,30\nrural,12\nhighway,5\n")
    r = await call(mcp, "table_import", {"name": "roads", "path": str(p)})
    assert not r.is_error, text_of(r)
    out = json.loads(text_of(r))
    assert out["dataset"] == "d1" and out["rows"] == 3
    r = await call(mcp, "table_import", {"name": "roads", "path": "roads.csv"})
    assert r.is_error and "bad_path" in text_of(r)
    r = await call(mcp, "plot_data", {
        "question": "Accidents per road type?", "kind": "bar",
        "table": {"dataset": "d1", "columns": ["n"], "labels": "road"},
    })  # fmt: skip
    assert not r.is_error, text_of(r)
    panel = svc.ws.workspace.get_panel(json.loads(text_of(r))["panel"])
    drawn = svc.datasets.meta(panel.dataset_ids[0])
    assert drawn.parents == ["d1"] and "table d1" in drawn.producer["description"]
    r = await call(mcp, "plot_data", {
        "question": "?", "kind": "line", "table": {"dataset": "d1", "columns": ["n"]},
    })  # fmt: skip
    assert r.is_error and "tn.put" in text_of(r)
