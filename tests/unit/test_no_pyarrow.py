"""Compute runs without pyarrow (69ix.7): it is the `analysis` extra's, for tier-2 code.

Each check runs in a fresh interpreter whose `import pyarrow` fails (`sys.modules["pyarrow"] =
None`), so a module that imports it, or a DuckDB call that falls back to it (DuckDB reads a
`pl.DataFrame` or returns `.pl()` / `.arrow()` through pyarrow), fails the test."""

from __future__ import annotations

import os
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]

BLOCK = "import sys\nsys.modules['pyarrow'] = None\nsys.modules['pandas'] = None\n"


def _run(code: str, tmp_path: Path) -> None:
    script = tmp_path / "no_pyarrow.py"
    script.write_text(BLOCK + textwrap.dedent(code))
    out = subprocess.run(
        [sys.executable, str(script)],
        cwd=ROOT,
        env={**os.environ, "PYTHONPATH": str(ROOT)},  # tests.unit helpers
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    assert out.returncode == 0, out.stderr[-4000:]
    assert "pyarrow" not in out.stderr, out.stderr[-4000:]


@pytest.mark.slow
def test_every_compute_module_imports_without_pyarrow(tmp_path):
    _run(
        """
        import importlib, pkgutil
        import telemetry_nerd

        names = [
            m.name for m in pkgutil.walk_packages(telemetry_nerd.__path__, "telemetry_nerd.")
            if not m.name.endswith("__main__")  # runs a server
        ]
        for name in names:
            importlib.import_module(name)
        assert len(names) > 80, len(names)  # the walk found the package
        assert "pyarrow" not in {m.split(".")[0] for m in sys.modules if sys.modules[m]}
        """,
        tmp_path,
    )


@pytest.mark.slow
def test_compute_call_and_a_tier2_round_trip_without_pyarrow(tmp_path):
    """A representative path end to end: a dataset exported as the daemon exports it and
    analysed through the compute handler, then a run dir read by `tn`, an output put and its
    ingest planned (Arrow IPC in and out)."""
    _run(
        f"""
        import os
        from pathlib import Path

        import polars as pl

        from telemetry_nerd import tn
        from telemetry_nerd.exchange import fmt
        from tests.unit.compute_inputs import Inputs, dataset_meta
        from tests.unit.determinism_ops import NOW, STEP, grid
        from tests.unit.run_dirs import Runs

        tmp = Path({str(tmp_path)!r})
        inputs = Inputs(tmp / "compute")
        res = grid(NOW - 7_200_000, NOW, 3, None)
        d = inputs.put(dataset_meta("d1", "up", NOW - 7_200_000, NOW, STEP), res)
        a = inputs.call("diagnostics.summary", {{"dataset": d}}, now_ms=NOW)
        assert a["series"], a

        runs = Runs(tmp)
        src = runs.put_ts()
        os.environ[fmt.ENV_RUN_DIR] = str(runs.prepare("n1", [src]))
        df = tn.dataset(src)
        assert isinstance(df, pl.DataFrame) and df.height == 4
        tn.put(df.with_columns(pl.col("avg") * 2), like=src)
        plan = runs.ingest("n1")
        assert plan["issues"] == [] and len(plan["outputs"]) == 1, plan
        doubled = runs.datasets[plan["stored"]["out1"]].tables["rows"]
        assert doubled["avg"].sum() == 2 * df["avg"].sum()
        """,
        tmp_path,
    )
