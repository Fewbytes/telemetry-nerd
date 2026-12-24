"""The daemon runs without pyarrow (69ix.7): it is the `analysis` extra's, for tier-2 code.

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
        env={**os.environ, "PYTHONPATH": str(ROOT)},  # tests.unit.fakes
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    assert out.returncode == 0, out.stderr[-4000:]
    assert "pyarrow" not in out.stderr, out.stderr[-4000:]


@pytest.mark.slow
def test_every_daemon_module_imports_without_pyarrow(tmp_path):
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
        assert len(names) > 100, len(names)
        assert "pyarrow" not in {m.split(".")[0] for m in sys.modules if sys.modules[m]}
        """,
        tmp_path,
    )


@pytest.mark.slow
def test_query_analyze_store_table_import_and_exchange_without_pyarrow(tmp_path):
    """A representative path end to end: a fetch through the series cache (DuckDB in and out),
    a stored dataset read back and analysed, a CSV table imported and read, and a run dir
    exported to Arrow IPC and an output ingested back."""
    _run(
        f"""
        import asyncio
        import os
        from pathlib import Path

        import polars as pl

        from telemetry_nerd import tn
        from telemetry_nerd.exchange import fmt
        from telemetry_nerd.exchange.run import RunExchange
        from tests.unit.fakes import make_service

        tmp = Path({str(tmp_path)!r})
        svc = make_service(tmp)
        out = asyncio.run(svc.query("up", start="now-2h", end="now-1h", step="1m"))
        d = out["dataset"]
        asyncio.run(svc.query("up", start="now-2h", end="now-1h", step="1m"))  # cache hit
        meta, res = svc.datasets.get(d)
        assert isinstance(res.buckets, pl.DataFrame) and res.buckets.height > 0
        assert res.buckets.schema["count"] == pl.Int64
        a = svc.analyze(d)
        assert a["series"], a

        imp = svc.import_table("t", csv="g,n,when\\na,3,2024-01-01T00:00:00Z\\nb,5,2024-01-02T00:00:00Z\\n",
                               time_column="when")
        _, rows = svc.datasets.get_table(imp["dataset"])
        assert rows["n"].to_list() == [3, 5], rows

        rx = RunExchange(svc.datasets, tmp / "runs")
        run = rx.prepare_run("n1", [d])
        os.environ[fmt.ENV_RUN_DIR] = str(run)
        df = tn.dataset(d)
        assert isinstance(df, pl.DataFrame) and df.height == res.buckets.height
        tn.put(df.with_columns(pl.col("avg") * 2), like=d)
        got = rx.ingest_run("n1", succeeded=True)
        assert got.issues == [] and len(got.datasets) == 1, got
        _, doubled = svc.datasets.get(got.datasets[0].dataset_id)
        assert doubled.buckets["avg"].sum() == 2 * res.buckets["avg"].sum()
        """,
        tmp_path,
    )
