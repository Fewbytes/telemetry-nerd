"""Golden session `code_tables` (69ix.56), compute attached: run_code with table inputs and
tn.put_table outputs. An imported table read with tn.table; a grouped aggregate stored with
tn.put_table (a key, exact counts, an interval column); a time series computed from the table
alone (scoped to the table: source and scope in its output summary); a put_table output read back
as an input, and stored again with a time column; a put_table the kernel refuses (an issue, no
dataset). Self-contained: no source is queried."""

from __future__ import annotations

from typing import Any

from tests.blackbox.golden import Session, missing

DEPLOYS = (
    "time,service,minutes,ok\n"
    "2026-01-04T21:00:00Z,api,12,true\n"
    "2026-01-04T21:30:00Z,web,30,true\n"
    "2026-01-04T22:00:00Z,api,8,false\n"
    "2026-01-04T22:30:00Z,db,45,true\n"
    "2026-01-04T23:00:00Z,api,10,true\n"
    "2026-01-04T23:30:00Z,web,25,false\n"
)

PER_SERVICE = """\
import polars as pl

t = tn.table("deploys")
print(t.shape, t.schema)
g = (
    t.group_by("service")
    .agg(
        pl.len().alias("deploys"),
        pl.col("minutes").mean().alias("mean_minutes"),
        pl.col("ok").mean().alias("ok_share"),
    )
    .sort("service")
    .with_columns(
        (pl.col("ok_share") * 0.8).alias("ok_lo"),
        pl.min_horizontal(pl.col("ok_share") * 1.2, pl.lit(1.0)).alias("ok_hi"),
    )
)
tn.put_table(
    g, name="per_service", key="service", exact="deploys",
    intervals={"ok_share": ["ok_lo", "ok_hi"]},
    uncertainty={"method": "golden fixture band", "level": 0.9},
    description="deploys per service",
)
hourly = (
    t.with_columns(ts_ms=(pl.col("time").dt.epoch("ms") // 3_600_000) * 3_600_000)
    .group_by("ts_ms")
    .agg(pl.col("minutes").sum().cast(pl.Float64).alias("avg"))
    .sort("ts_ms")
)
tn.put(
    hourly, name="minutes_per_hour", step_ms=3_600_000, resolution_ms=3_600_000,
    start_ms=1767560400000, end_ms=1767571200000, exact=True,
)
"""

READ_BACK = """\
import polars as pl

[h] = tn.inputs
t = tn.table(h)
print(t.columns, t.height)
at = pl.Series("at", [1767560400000, 1767564000000, 1767567600000]).cast(pl.Datetime("ms", "UTC"))
tn.put_table(
    t.select("service", "deploys").with_columns(at), name="stamped", key="service",
    exact="deploys", time_column="at",
)
"""

DUPLICATE_KEY = """\
import polars as pl

tn.put_table(pl.DataFrame({"k": ["a", "a"], "v": [1, 2]}), name="dup", key="k")
"""


def _outputs(out: Any) -> dict[str, str]:
    if not isinstance(out, dict):
        return {}
    return {
        o["name"]: o["dataset"]
        for o in out.get("outputs") or []
        if isinstance(o, dict) and "name" in o and "dataset" in o
    }


async def run_code_tables(s: Session) -> None:
    imp = await s.tool(
        "table_import", {"name": "deploys", "csv": DEPLOYS, "time_column": "time"},
        id="table_import",
    )  # fmt: skip
    did = imp.get("dataset") if isinstance(imp, dict) else None
    did = did or missing("d")
    run = await s.tool(
        "run_code", {"code": PER_SERVICE, "inputs": [did]}, id="run_code-table-input"
    )
    per = _outputs(run).get("per_service") or missing("d")
    await s.tool("run_code", {"code": READ_BACK, "inputs": [per]}, id="run_code-table-output-input")
    await s.tool("run_code", {"code": DUPLICATE_KEY}, id="run_code-put_table-invalid")
    node = run.get("code_node") if isinstance(run, dict) else None
    if node:
        await s.tool("rerun_code", {"code_node": node}, id="rerun_code-table-input")
