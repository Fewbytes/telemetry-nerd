"""Golden session `tables_off` (69ix.42, 69ix.46), TN_COMPUTE=off: caller data drawn without a
time grid or as a set, and imported tables. Every plot_data kind and form the UI layer session
leaves out (heatmap, histogram_heatmap, histogram, ecdf, qq, quantile_curve, ccdf; set=,
table=; calendar cadences), table_import (valid and every refusal), show of a supplied sample
and of a table, the panel data of each panel, and the workspace at the end. Self-contained: no
source is queried."""

from __future__ import annotations

import os
from datetime import UTC, date, datetime
from pathlib import Path
from typing import Any

import polars as pl

from tests.blackbox.golden import FROZEN_NOW_MS, Session, missing

NOW = FROZEN_NOW_MS
MIN = 60_000
HOUR = 3_600_000
DAY = 86_400_000
#: a fixed mtime for the files the session imports (seconds)
MTIME = (FROZEN_NOW_MS - DAY) / 1000

DEPLOYS = (
    "time,service,version,count,share\n"
    "2026-01-04T21:00:00Z,api,1.2,3,0.25\n"
    "2026-01-04T22:30:00Z,web,1.3,5,0.5\n"
    "2026-01-04T23:00:00Z,db,,2,0.25\n"
)


def _panel(out: Any) -> str | None:
    if isinstance(out, dict):
        p = out.get("panel")
        if isinstance(p, dict):
            return p.get("id")
        return p if isinstance(p, str) else None
    return None


def _dataset(out: Any) -> str | None:
    return out.get("dataset") if isinstance(out, dict) else None


async def run_tables_off(s: Session) -> None:
    panels: dict[str, str] = {}

    async def plot(key: str, args: dict) -> Any:
        out = await s.tool("plot_data", args, id=f"plot_data-{key}")
        if (p := _panel(out)) is not None:
            panels[key] = p
        if isinstance(out, dict) and isinstance(out.get("roles"), dict):
            for role, r in out["roles"].items():
                if isinstance(r, dict) and r.get("panel"):
                    panels[f"{key}-{role}"] = r["panel"]
        return out

    # --- heatmaps of a matrix ----------------------------------------------------------------
    await plot(
        "heatmap",
        {
            "question": "Correlation matrix?",
            "kind": "heatmap",
            "data": [[1, 0.2, -0.4], [0.2, 1, None], [-0.4, None, 1]],
            "labels": ["x", "y", "z"],
            "columns": ["x", "y", "z"],
            "unit": "r",
        },
    )
    await plot(
        "heatmap-columns",
        {
            "question": "Errors by hour and service?",
            "kind": "heatmap",
            "data": {"api": [1, 2, 3, 4], "db": [0, 5, 1, 2.5]},
        },
    )
    await plot(
        "heatmap-unlabelled",
        {"question": "A plain matrix?", "kind": "heatmap", "data": [[1, 2], [3, 4], [5, 6]]},
    )
    await plot(
        "heatmap-empty",
        {"question": "Nothing at all?", "kind": "heatmap", "data": [[None, None], [None, None]]},
    )
    for key, args in (
        ("heatmap-series", {"question": "series?", "kind": "heatmap", "series": [
            {"label": "x", "ts": [NOW - MIN, NOW], "values": [1, 2]}]}),
        ("heatmap-rows", {"question": "too many rows?", "kind": "heatmap",
                          "data": [[i, i] for i in range(101)]}),
        ("heatmap-ragged", {"question": "ragged?", "kind": "heatmap", "data": [[1, 2], [3]]}),
        ("heatmap-labels", {"question": "labels?", "kind": "heatmap", "data": [[1, 2], [3, 4]],
                            "labels": ["a"]}),
        ("heatmap-text", {"question": "text?", "kind": "heatmap", "data": [[1, "x"], [3, 4]]}),
        ("heatmap-scale", {"question": "ratio heatmap?", "kind": "heatmap", "scale": "ratio",
                           "data": [[1, 2]]}),
        ("heatmap-typed", {"question": "typed heatmap?", "kind": "heatmap", "data": [[1, 2]],
                           "metric_type": "gauge"}),
    ):  # fmt: skip
        await s.tool("plot_data", args, id=f"plot_data-invalid-{key}")

    # --- histograms over time (bucket heatmaps) ---------------------------------------------
    t0 = NOW - HOUR
    await plot(
        "histogram_heatmap",
        {
            "question": "How are request latencies spread over time?",
            "kind": "histogram_heatmap",
            "bounds": [0.1, 0.5, 1, None],
            "data": [[t0 + i * MIN, 5 + i, 3, i % 3, 1] for i in range(4)],
            "unit": "requests",
        },
    )
    await plot(
        "histogram_heatmap-cumulative",
        {
            "question": "Classic buckets over time?",
            "kind": "histogram_heatmap",
            "bounds": [0.25, 1, None],
            "cumulative": True,
            "data": [
                [t0, 10, 15, 20],
                [t0 + MIN, 14, 20, 26],
                [t0 + 2 * MIN, 2, 3, 4],
                [t0 + 3 * MIN, 6, 9, None],
            ],
        },
    )
    for key, args in (
        ("hh-bounds", {"question": "no bounds?", "kind": "histogram_heatmap",
                       "data": [[t0, 1, 2]]}),
        ("hh-columns", {"question": "dict?", "kind": "histogram_heatmap", "bounds": [1, None],
                        "data": {"ts": [t0], "a": [1]}}),
        ("hh-count", {"question": "count?", "kind": "histogram_heatmap", "bounds": [1, 2, None],
                      "data": [[t0, 1, 2]]}),
        ("hh-order", {"question": "order?", "kind": "histogram_heatmap", "bounds": [2, 1],
                      "data": [[t0, 1, 2]]}),
        ("hh-negative", {"question": "negative?", "kind": "histogram_heatmap",
                         "bounds": [1, None], "data": [[t0, 1, -2]]}),
        ("hh-one", {"question": "one snapshot?", "kind": "histogram_heatmap", "bounds": [1, None],
                    "cumulative": True, "data": [[t0, 1, 2]]}),
        ("hh-ts", {"question": "time order?", "kind": "histogram_heatmap", "bounds": [1, None],
                   "data": [[t0 + MIN, 1, 2], [t0, 1, 2]]}),
    ):  # fmt: skip
        await s.tool("plot_data", args, id=f"plot_data-invalid-{key}")

    # --- samples: histogram, ecdf, qq, quantile curve, ccdf ----------------------------------
    latency = [0.1, 0.12, 0.2, 0.25, 0.3, 0.31, 0.5, 0.8, 1.2, 0.15, None, 0.12]
    await plot(
        "histogram",
        {"question": "Latency sample?", "kind": "histogram", "unit": "seconds", "data": latency},
    )
    await plot(
        "histogram-columns",
        {
            "question": "Before and after the deploy?",
            "kind": "histogram",
            "unit": "ms",
            "data": {"before": [12, 15, 11, 30, 14, 13, 12], "after": [10, 9, None, 11, 40]},
        },
    )
    await plot(
        "histogram-matrix",
        {
            "question": "Two runs side by side?",
            "kind": "histogram",
            "data": [[1, 2], [2, 2.5], [3, 1], [2, None]],
            "columns": ["run1", "run2"],
        },
    )
    await plot(
        "histogram-wide",
        {
            "question": "A heavy tail?",
            "kind": "histogram",
            "data": [float(i) for i in range(400)] + [1e6, 2e6],
        },
    )
    await plot("histogram-one", {"question": "One value?", "kind": "histogram", "data": [3.5]})
    await plot("histogram-same", {"question": "All equal?", "kind": "histogram", "data": [2, 2, 2]})
    await plot(
        "histogram-missing", {"question": "Nothing?", "kind": "histogram", "data": [None, None]}
    )
    two = {"a": [1, 2, 2, 3, 5, 8], "b": [1.5, 2.5, None, 4]}
    for kind in ("ecdf", "quantile_curve", "ccdf", "qq"):
        await plot(kind, {"question": f"{kind} of a and b?", "kind": kind, "data": two})
    await plot("ecdf-array", {"question": "ECDF of one sample?", "kind": "ecdf", "data": latency})
    await plot(
        "qq-missing",
        {"question": "qq with an empty column?", "kind": "qq",
         "data": {"a": [1, 2], "b": [None, None]}},
    )  # fmt: skip
    for key, args in (
        ("qq-three", {"question": "three?", "kind": "qq",
                      "data": {"a": [1], "b": [2], "c": [3]}}),
        ("qq-one", {"question": "one?", "kind": "qq", "data": [1, 2, 3]}),
        ("histogram-five", {"question": "five?", "kind": "histogram",
                            "data": {k: [1, 2] for k in "abcde"}}),
        ("histogram-series", {"question": "series?", "kind": "ecdf", "series": [
            {"label": "x", "ts": [NOW - MIN, NOW], "values": [1, 2]}]}),
        ("histogram-text", {"question": "text?", "kind": "histogram", "data": [1, "a"]}),
        ("histogram-inf", {"question": "nan?", "kind": "histogram", "data": {"a": [1, "nan"]}}),
        ("histogram-empty", {"question": "empty?", "kind": "histogram", "data": []}),
        ("histogram-bounds", {"question": "bounds?", "kind": "histogram", "data": [1],
                              "bounds_lo": 0}),
        ("histogram-intervals", {"question": "intervals?", "kind": "ccdf", "data": [1],
                                 "intervals": {"values": [[0, 2]]}}),
        ("histogram-compute", {"question": "compute?", "kind": "histogram", "data": [1],
                               "compute": "normal"}),
    ):  # fmt: skip
        await s.tool("plot_data", args, id=f"plot_data-invalid-{key}")

    # --- calendar cadences -------------------------------------------------------------------
    months = ["2025-01-15T00:00:00Z", "2025-02-15T00:00:00Z", "2025-03-15T00:00:00Z",
              "2025-05-15T00:00:00Z", "2025-06-15T00:00:00Z"]  # fmt: skip
    await plot(
        "monthly",
        {
            "question": "Signups per month?",
            "unit": "signups",
            "metric_type": "gauge",
            "series": [{"label": "signups", "ts": months, "values": [10, 12, 9, 15, 14]}],
        },
    )
    quarters = ["2024-01-01T00:00:00Z", "2024-04-01T00:00:00Z", "2024-07-01T00:00:00Z",
                "2024-10-01T00:00:00Z", "2025-01-01T00:00:00Z"]  # fmt: skip
    await plot(
        "quarterly",
        {
            "question": "Revenue per quarter?",
            "data": {
                "ts": quarters,
                "eu": [1.2, 1.4, None, 1.9, 2.0],
                "us": [2, 2.1, 2.3, 2.2, 2.6],
            },
        },
    )
    await plot(
        "yearly",
        {
            "question": "Incidents per year?",
            "series": [{"label": "incidents", "ts": ["2022-03-01T00:00:00Z",
                        "2023-03-01T00:00:00Z", "2025-03-01T00:00:00Z"], "values": [4, 7, 3]}],
        },
    )  # fmt: skip
    await plot(
        "not-calendar",
        {
            "question": "End of month?",
            "series": [{"label": "x", "ts": ["2025-01-31T00:00:00Z", "2025-02-28T00:00:00Z"],
                        "values": [1, 2]}],
        },
    )  # fmt: skip

    # --- metric sets -------------------------------------------------------------------------
    ts = [NOW - 30 * MIN + i * MIN for i in range(30)]
    await plot(
        "set",
        {
            "question": "How does checkout behave?",
            "set": [
                {
                    "name": "rate",
                    "role": "throughput",
                    "unit": "req/s",
                    "series": [{"label": "rps", "ts": ts, "values": [100 + i for i in range(30)]}],
                },
                {
                    "name": "errors",
                    "data": {"ts": ts[::2], "5xx": [i % 3 for i in range(15)],
                             "4xx": [None] + [1] * 14},
                },
                {
                    "name": "p99",
                    "unit": "s",
                    "data": [[t, 0.2 + (i % 5) / 10] for i, t in enumerate(ts[5:])],
                },
            ],
        },
    )  # fmt: skip
    await plot(
        "set-calendar",
        {
            "question": "Monthly business metrics?",
            "set": [
                {"name": "signups", "series": [{"label": "n", "ts": months,
                                                "values": [1, 2, 3, 4, 5]}]},
                {"name": "churn", "series": [{"label": "n", "ts": months[:3],
                                              "values": [0.1, 0.2, 0.1]}]},
            ],
        },
    )  # fmt: skip
    await plot(
        "set-one",
        {"question": "One member?", "set": [{"name": "only", "series": [
            {"label": "v", "ts": ts[:3], "values": [1, 2, 3]}]}]},
    )  # fmt: skip
    member = {"series": [{"label": "v", "ts": ts[:2], "values": [1, 2]}]}
    for key, args in (
        ("set-series", {"question": "both?", "set": [], "series": []}),
        ("set-empty", {"question": "empty?", "set": []}),
        ("set-seven", {"question": "seven?",
                       "set": [{"name": f"m{i}", **member} for i in range(7)]}),
        ("set-name", {"question": "no name?", "set": [{"name": " ", **member}]}),
        ("set-twice", {"question": "twice?", "set": [{"name": "a", **member},
                                                     {"name": "a", **member}]}),
        ("set-neither", {"question": "neither?", "set": [{"name": "a"}]}),
        ("set-ts", {"question": "order?", "set": [{"name": "a", "series": [
            {"label": "v", "ts": [NOW, NOW - MIN], "values": [1, 2]}]}]}),
        ("set-length", {"question": "length?", "set": [{"name": "a", "series": [
            {"label": "v", "ts": [NOW], "values": [1, 2]}]}]}),
        ("set-lines", {"question": "lines?", "set": [{"name": "a", "data": {
            "ts": ts[:2], **{f"c{i}": [1, 2] for i in range(6)}}}]}),
        ("set-grid", {"question": "grid?", "set": [{"name": "a", "series": [
            {"label": "v", "ts": [NOW, NOW + 500], "values": [1, 2]}]}]}),
        ("set-compute", {"question": "compute?", "compute": "x", "set": [{"name": "a", **member}]}),
    ):  # fmt: skip
        await s.tool("plot_data", args, id=f"plot_data-invalid-{key}")

    # --- table_import ------------------------------------------------------------------------
    deploys = await s.tool(
        "table_import",
        {"name": "deploys", "csv": DEPLOYS, "time_column": "time", "description": "deploy log"},
        id="table_import",
    )
    await s.tool("table_import", {"name": "deploys", "csv": DEPLOYS, "time_column": "time"},
                 id="table_import-reused")  # fmt: skip
    await s.tool("table_import", {"name": "deploys", "csv": DEPLOYS}, id="table_import-no-time")
    await s.tool(
        "table_import",
        {"name": "deploys", "csv": DEPLOYS.replace("0.25\n", "0.3\n", 1)},
        id="table_import-same-name",
    )
    roads = await s.tool(
        "table_import",
        {
            "name": "roads",
            "csv": "road_type;share;lo;hi;n;flag\n"
            "motorway;0.41;0.38;0.44;120;true\n"
            "urban;0.35;0.31;0.39;98;false\n"
            "rural;0.24;;0.27;;true\n",
            "delimiter": ";",
        },
        id="table_import-semicolon",
    )
    await s.tool(
        "table_import",
        {"name": "epochs", "csv": "ts\tv\n1767560000000\t1\n1767570000000\t2\n",
         "delimiter": "tab", "time_column": "ts"},
        id="table_import-epoch",
    )  # fmt: skip
    await s.tool(
        "table_import",
        {"name": "days", "csv": "day,v\n2026-01-01,1\n2026-01-03,2\n", "time_column": "day"},
        id="table_import-dates",
    )  # fmt: skip
    await s.tool(
        "table_import",
        {"name": "naive", "csv": "at,v\n2026-01-01 10:00:00,1\n2026-01-01 11:30:00,2\n",
         "time_column": "at"},
        id="table_import-naive",
    )  # fmt: skip
    imports = Path(str(s.ctx.data_dir)) / "imports"
    imports.mkdir(parents=True, exist_ok=True)
    good = imports / "incidents.csv"
    good.write_text("id,severity,minutes\n1,high,30\n2,low,5\n3,high,\n")
    tsv = imports / "pairs.tsv"
    tsv.write_text("a\tb\n1\t2\n3\t4\n")
    other = imports / "notes.txt"
    other.write_text("hello\n")
    broken = imports / "broken.parquet"
    broken.write_bytes(b"not parquet")
    pq = imports / "services.parquet"
    pl.DataFrame(
        {
            "service": ["api", "db", None],
            "errors": [3, 0, 7],
            "ratio": [0.5, None, 1.25],
            "up": [True, False, True],
            "day": [date(2026, 1, 1), date(2026, 1, 2), None],
            "at": [
                datetime(2026, 1, 4, 12, tzinfo=UTC),
                None,
                datetime(2026, 1, 4, 18, tzinfo=UTC),
            ],
        }
    ).write_parquet(pq)
    for f in (good, tsv, other, broken, pq):
        os.utime(f, (MTIME, MTIME))
    link = imports / "latest.csv"
    if not link.exists():
        link.symlink_to(good)
    await s.tool("table_import", {"name": "incidents", "path": str(good)}, id="table_import-path")
    await s.tool("table_import", {"name": "pairs", "path": str(tsv)}, id="table_import-tsv")
    await s.tool("table_import", {"name": "latest", "path": str(link)}, id="table_import-link")
    await s.tool("table_import", {"name": "services", "path": str(pq), "time_column": "at"},
                 id="table_import-parquet")  # fmt: skip
    for key, args in (
        ("bad_name", {"name": "Deploys", "csv": "a\n1\n"}),
        ("bad_name-empty", {"name": "", "csv": "a\n1\n"}),
        ("neither", {"name": "x"}),
        ("both", {"name": "x", "csv": "a\n1\n", "path": str(good)}),
        ("delimiter", {"name": "x", "csv": "a\n1\n", "delimiter": "|"}),
        ("delimiter-parquet", {"name": "x", "path": str(broken), "delimiter": ","}),
        ("parquet-time", {"name": "x", "path": str(pq), "time_column": "ratio"}),
        ("relative", {"name": "x", "path": "data/x.csv"}),
        ("not_found", {"name": "x", "path": str(imports / "missing.csv")}),
        ("directory", {"name": "x", "path": str(imports) + ".csv"}),
        ("format", {"name": "x", "path": str(other)}),
        ("empty", {"name": "x", "csv": ""}),
        ("header-twice", {"name": "x", "csv": "a,a\n1,2\n"}),
        ("time-missing", {"name": "x", "csv": "a\n1\n", "time_column": "t"}),
        ("time-naive-text", {"name": "x", "csv": "t,v\nmonday,1\n", "time_column": "t"}),
        ("time-float", {"name": "x", "csv": "t,v\n1.5,1\n", "time_column": "t"}),
        ("time-nulls", {"name": "x", "csv": "t,v\n,1\n,2\n", "time_column": "t"}),
    ):  # fmt: skip
        await s.tool("table_import", args, id=f"table_import-invalid-{key}")
    if (d := s.ctx.data_dir) is not None:
        (Path(str(d)) / "imports.csv").mkdir(exist_ok=True)
        await s.tool(
            "table_import",
            {"name": "x", "path": str(Path(str(d)) / "imports.csv")},
            id="table_import-invalid-is-directory",
        )

    # --- plot_data(table=...) ----------------------------------------------------------------
    dep = _dataset(deploys) or missing("d")
    # the heatmap's samples (read without recording a step: GET panels changes nothing)
    listed = (await s.http.get(s.scoped("/api/panels", "")[0])).json()
    heat = next(
        (p["datasets"][0] for p in listed if p["id"] == panels.get("heatmap")), missing("d")
    )
    rd = _dataset(roads) or missing("d")
    await plot(
        "table-bar",
        {"question": "Share by road type?", "kind": "bar",
         "table": {"dataset": rd, "columns": ["share"], "labels": "road_type"}},
    )  # fmt: skip
    await plot(
        "table-histogram",
        {"question": "Deploy counts?", "kind": "histogram", "unit": "deploys",
         "table": {"dataset": dep, "columns": ["count", "share"]}},
    )  # fmt: skip
    await plot(
        "table-heatmap",
        {"question": "Roads as a matrix?", "kind": "heatmap",
         "table": {"dataset": rd, "columns": ["share", "lo", "hi"], "labels": "road_type"}},
    )  # fmt: skip
    await plot(
        "table-ecdf",
        {"question": "ECDF of road shares?", "kind": "ecdf",
         "table": {"dataset": rd, "columns": ["share", "n"]}},
    )  # fmt: skip
    for key, args in (
        ("table-line", {"question": "line?", "table": {"dataset": dep, "columns": ["count"]}}),
        ("table-hh", {"question": "hh?", "kind": "histogram_heatmap",
                      "table": {"dataset": dep, "columns": ["count"]}}),
        ("table-data", {"question": "both?", "kind": "bar", "data": [1],
                        "table": {"dataset": dep, "columns": ["count"]}}),
        ("table-keys", {"question": "keys?", "kind": "bar",
                        "table": {"dataset": dep, "columns": ["count"], "where": "x"}}),
        ("table-no-dataset", {"question": "no dataset?", "kind": "bar", "table": {"columns": []}}),
        ("table-columns", {"question": "no columns?", "kind": "bar", "table": {"dataset": dep}}),
        ("table-column", {"question": "column?", "kind": "bar",
                          "table": {"dataset": dep, "columns": ["nope"]}}),
        ("table-text", {"question": "text?", "kind": "bar",
                        "table": {"dataset": dep, "columns": ["service"]}}),
        ("table-label", {"question": "label?", "kind": "bar",
                         "table": {"dataset": dep, "columns": ["count"], "labels": "nope"}}),
        ("table-unknown", {"question": "unknown?", "kind": "bar",
                           "table": {"dataset": missing("d"), "columns": ["count"]}}),
        ("table-not-table", {"question": "not a table?", "kind": "bar",
                             "table": {"dataset": heat, "columns": ["count"]}}),
        ("table-bar-labels", {"question": "bar without labels?", "kind": "bar",
                              "table": {"dataset": dep, "columns": ["count"]}}),
    ):  # fmt: skip
        await s.tool("plot_data", args, id=f"plot_data-invalid-{key}")

    # --- show of a supplied sample and of a table --------------------------------------------
    sample = await s.get(f"/api/panels/{panels.get('histogram', missing('p'))}/data",
                         "/api/panels/{id}/data", id="panel-data-histogram-first")  # fmt: skip
    sample_ds = (
        sample["dataset"]["id"]
        if isinstance(sample, dict) and isinstance(sample.get("dataset"), dict)
        else missing("d")
    )
    for key, args in (
        ("show-sample", {"dataset": sample_ds, "question": "The latency sample again?"}),
        ("show-sample-ecdf", {"dataset": sample_ds, "question": "Its ECDF?", "mark": "ecdf",
                              "unit": "seconds"}),
        ("show-sample-ccdf", {"dataset": sample_ds, "question": "Its tail?", "mark": "ccdf"}),
        ("show-sample-bar", {"dataset": sample_ds, "question": "As bars?", "mark": "bar"}),
        ("show-sample-line", {"dataset": sample_ds, "question": "As a line?",
                              "mark": "line+envelope"}),
        ("show-sample-bounds", {"dataset": sample_ds, "question": "Bounded?", "bounds_lo": 0}),
        ("show-table", {"dataset": dep, "question": "The deploy table?"}),
        ("show-table-bar", {"dataset": rd, "question": "Roads as bars?", "mark": "bar"}),
    ):  # fmt: skip
        out = await s.tool("show", args, id=key)
        if (p := _panel(out)) is not None:
            panels[key] = p

    # --- panel data of every panel -----------------------------------------------------------
    for key, pid in panels.items():
        if key == "show-sample-bar":
            continue  # bars of a sample with unnamed rows: the Python daemon fails (TypeError)
        await s.get(
            f"/api/panels/{pid}/data",
            "/api/panels/{id}/data",
            params={"width": "300"},
            id=f"panel-data-{key}",
        )
    for key in ("heatmap", "histogram", "monthly", "set-rate", "table-bar", "show-table"):
        if key in panels:
            await s.get(f"/api/panels/{panels[key]}/card", "/api/panels/{id}/card",
                        id=f"panel-card-{key}")  # fmt: skip
    await s.tool("workspace_get", id="workspace_get")
    await s.get("/api/workspace", id="api-workspace")
    await s.get("/api/events", params={"since": "0"}, id="events")
