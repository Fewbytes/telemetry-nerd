"""plot_data: series supplied by the caller are drawn as a panel with no source behind them."""

from __future__ import annotations

import json
from datetime import UTC, datetime

import pytest

from telemetry_nerd.core.metric_set import parse_metric_set
from telemetry_nerd.mcp.server import build_mcp

from .fakes import NOW, make_service
from .test_mcp import call, text_of

MINUTE = 60_000
SERIES = [
    {"label": "cats", "ts": [NOW - 2 * MINUTE, NOW - MINUTE, NOW], "values": [1, 4, 2]},
    {"label": "dogs", "ts": [NOW - 2 * MINUTE, NOW], "values": [3, 5]},
]


async def test_supplied_series_become_a_panel_without_touching_the_source(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    r = await call(
        mcp, "plot_data", {"question": "Cats vs dogs?", "series": SERIES, "unit": "pets"}
    )
    assert not r.is_error, text_of(r)
    assert json.loads(text_of(r))["url"] == "http://x/#/panel/p1"
    panel = svc.workspace.get_panel("p1")
    assert panel.question == "Cats vs dogs?"
    assert panel.spec["y"]["unit"] == "pets"
    assert panel.spec["y"]["unit_provenance"] == "provided by claude"
    meta, result = svc.datasets.get(panel.dataset_ids[0])
    assert meta.step_ms == MINUTE and meta.code_node == "inline"
    rows = {(row["series_id"], row["ts_ms"]): row["avg"] for row in result.buckets.to_pylist()}
    assert sorted(rows.values()) == [1, 2, 3, 4, 5]
    assert sorted(json.loads(s["labels"])["series"] for s in result.series.to_pylist()) == [
        "cats",
        "dogs",
    ]
    (note,) = [
        c for c in svc.panel_data("p1", width_px=800)["located"] if c["code"] == "code_output"
    ]
    assert note["message"].startswith("Data supplied by Claude")
    assert "code node" not in note["message"]


async def test_plot_data_and_plot_csv_record_caller_type_and_bounds_as_provenance(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    r = await call(
        mcp,
        "plot_data",
        {
            "question": "Cats?",
            "series": SERIES,
            "metric_type": "gauge",
            "bounds_lo": 0,
            "bounds_hi": 10,
        },
    )
    assert not r.is_error, text_of(r)
    r = await call(
        mcp,
        "plot_csv",
        {
            "question": "Hits?",
            "csv": f"ts,a\n{NOW - MINUTE},1\n{NOW},2\n",
            "metric_type": "counter",
        },
    )
    assert not r.is_error, text_of(r)
    y = svc.workspace.get_panel("p1").spec["y"]
    assert y["asserted_type"] == {"type": "gauge", "by": "claude"}
    assert y["asserted_bounds"] == {"lo": 0, "hi": 10, "by": "claude"}
    y = svc.workspace.get_panel("p2").spec["y"]
    assert y["asserted_type"] == {"type": "counter", "by": "claude"}
    assert y["asserted_bounds"] is None


async def test_plot_data_refuses_type_on_a_kind_that_cannot_record_it(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    r = await call(
        mcp,
        "plot_data",
        {"question": "q?", "data": [1, 2, 3], "kind": "histogram", "metric_type": "gauge"},
    )
    assert r.is_error
    assert "kind=line only" in text_of(r)


@pytest.mark.parametrize(
    ("series", "complaint"),
    [
        ([], "at least one series"),
        ([{"label": "a", "ts": [NOW], "values": [1, 2]}], "same length"),
        (
            [{"label": "a", "ts": [NOW, NOW - MINUTE], "values": [1, 2]}],
            "ts_not_increasing: series 'a': ts must be strictly increasing, index 1",
        ),
        (
            [{"label": "a", "ts": [NOW], "values": [None]}],
            "not_finite: series 'a': values must be finite numbers, index 0",
        ),
        ([{"label": "", "ts": [NOW], "values": [1]}], "needs a label"),
        ([{"label": "a", "ts": [NOW, NOW + 1], "values": [1, 2]}], "round them to whole seconds"),
    ],
)
async def test_malformed_series_are_refused_with_the_reason(tmp_path, series, complaint):
    mcp = build_mcp(make_service(tmp_path), "http://x")
    r = await call(mcp, "plot_data", {"question": "q?", "series": series})
    assert r.is_error
    assert complaint in text_of(r)


CSV = "ts,a,b\n{t0},1,4\n{t1},2,\n{t2},3,6\n"


def csv_text(*stamps: int) -> str:
    return CSV.format(**{f"t{i}": t for i, t in enumerate(stamps)})


async def test_csv_with_an_empty_cell_becomes_a_line_panel_with_one_gap(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    iso = lambda ms: datetime.fromtimestamp(ms / 1000, UTC).isoformat()
    text = csv_text(iso(NOW - 2 * MINUTE), iso(NOW - MINUTE), iso(NOW))
    r = await call(mcp, "plot_csv", {"question": "a and b?", "csv": text, "unit": "pets"})
    assert not r.is_error, text_of(r)
    panel = svc.workspace.get_panel("p1")
    assert panel.spec["y"]["unit_provenance"] == "provided by claude"
    _, result = svc.datasets.get(panel.dataset_ids[0])
    labels = {s["series_id"]: json.loads(s["labels"])["series"] for s in result.series.to_pylist()}
    points = sorted(
        (labels[b["series_id"]], b["ts_ms"], b["avg"]) for b in result.buckets.to_pylist()
    )
    assert points == [
        ("a", NOW - 2 * MINUTE, 1),
        ("a", NOW - MINUTE, 2),
        ("a", NOW, 3),
        ("b", NOW - 2 * MINUTE, 4),
        ("b", NOW, 6),
    ]


def _lines(count: int) -> list[dict]:
    return [
        {"label": f"s{i}", "ts": [NOW - MINUTE, NOW], "values": [i, i + 1]} for i in range(count)
    ]


@pytest.mark.parametrize(("count", "complaint"), [(6, "small multiples"), (8, "small multiples")])
async def test_six_to_eight_series_are_refused_with_the_small_multiples_hint(
    tmp_path, count, complaint
):
    mcp = build_mcp(make_service(tmp_path), "http://ui")
    r = await call(mcp, "plot_data", {"question": "q?", "series": _lines(count)})
    assert r.is_error
    assert complaint in text_of(r)


async def test_nine_series_are_over_the_limit(tmp_path):
    mcp = build_mcp(make_service(tmp_path), "http://ui")
    r = await call(mcp, "plot_data", {"question": "q?", "series": _lines(9)})
    assert r.is_error
    assert "limit is 8, received 9" in text_of(r)


async def test_five_series_are_still_drawn(tmp_path):
    mcp = build_mcp(make_service(tmp_path), "http://ui")
    r = await call(mcp, "plot_data", {"question": "q?", "series": _lines(5)})
    assert not r.is_error


async def test_labelled_columns_with_a_null_become_a_line_panel_with_a_gap(tmp_path):
    service = make_service(tmp_path)
    mcp = build_mcp(service, "http://ui")
    data = {"ts": [NOW - 2 * MINUTE, NOW - MINUTE, NOW], "cats": [1, None, 3], "dogs": [4, 5, 6]}
    r = await call(mcp, "plot_data", {"question": "q?", "data": data})
    assert not r.is_error
    panel = service.workspace.get_panel(json.loads(text_of(r))["panel"])
    _, result = service.datasets.get(panel.dataset_ids[0])
    points = {}
    labels = {s["series_id"]: json.loads(s["labels"])["series"] for s in result.series.to_pylist()}
    for b in result.buckets.to_pylist():
        points.setdefault(labels[b["series_id"]], []).append(b["ts_ms"])
    assert points == {
        "cats": [NOW - 2 * MINUTE, NOW],
        "dogs": [NOW - 2 * MINUTE, NOW - MINUTE, NOW],
    }


async def test_matrix_time_column_does_not_count_against_the_series_limit(tmp_path):
    mcp = build_mcp(make_service(tmp_path), "http://ui")
    rows = [[NOW - MINUTE, *range(8)], [NOW, *range(8)]]
    r = await call(mcp, "plot_data", {"question": "q?", "data": rows})
    assert r.is_error
    assert "small multiples" in text_of(r)


async def test_matrix_with_named_columns_draws_one_line_per_value_column(tmp_path):
    service = make_service(tmp_path)
    mcp = build_mcp(service, "http://ui")
    rows = [[NOW - MINUTE, 1, 2], [NOW, 3, 4]]
    r = await call(
        mcp, "plot_data", {"question": "q?", "data": rows, "columns": ["when", "a", "b"]}
    )
    assert not r.is_error
    panel = service.workspace.get_panel(json.loads(text_of(r))["panel"])
    _, result = service.datasets.get(panel.dataset_ids[0])
    assert sorted(json.loads(s["labels"])["series"] for s in result.series.to_pylist()) == [
        "a",
        "b",
    ]


async def test_series_and_data_together_are_refused(tmp_path):
    mcp = build_mcp(make_service(tmp_path), "http://ui")
    r = await call(mcp, "plot_data", {"question": "q?", "series": SERIES, "data": {"ts": [1]}})
    assert r.is_error
    assert "exactly one of series or data" in text_of(r)


async def test_plot_data_heatmap_kind_draws_a_matrix_and_refuses_series_and_csv(tmp_path):
    service = make_service(tmp_path)
    mcp = build_mcp(service, "http://ui")
    matrix = [[float(r * 10 + c) for c in range(10)] for r in range(10)]
    r = await call(mcp, "plot_data", {"question": "q?", "kind": "heatmap", "data": matrix})
    assert not r.is_error, text_of(r)
    data = service.panel_data(json.loads(text_of(r))["panel"], width_px=800)
    assert len(data["row_labels"]) == len(data["column_labels"]) == 10

    r = await call(mcp, "plot_data", {"question": "q?", "kind": "heatmap", "series": SERIES})
    assert r.is_error and "takes data" in text_of(r)
    r = await call(mcp, "plot_csv", {"question": "q?", "csv": "a,b\n1,2\n", "kind": "heatmap"})
    assert r.is_error and "not drawable" in text_of(r)


async def test_step_is_the_data_interval_not_the_epoch_offset(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    start = 1_700_000_000_000
    ts = [start + i * 300_000 for i in range(6)]
    r = await call(
        mcp,
        "plot_data",
        {"question": "q?", "series": [{"label": "a", "ts": ts, "values": [1, 2, 3, 4, 5, 6]}]},
    )
    assert not r.is_error, text_of(r)
    meta, _ = svc.datasets.get(svc.workspace.get_panel("p1").dataset_ids[0])
    assert meta.step_ms == 300_000


@pytest.mark.parametrize(
    ("tool", "args"),
    [
        ("plot_data", {"series": SERIES}),
        ("plot_csv", {"csv": f"ts,a\n{NOW - MINUTE},1\n{NOW},2\n"}),
    ],
)
async def test_naming_a_compute_feature_is_refused_and_drawing_without_it_works(
    tmp_path, tool, args
):
    mcp = build_mcp(make_service(tmp_path), "http://ui")
    r = await call(mcp, tool, {"question": "q?", "compute": "forecast", **args})
    assert r.is_error
    assert f"{tool}: compute_unavailable: compute='forecast' needs a compute server" in text_of(r)
    assert "drop the `compute` field to draw the plain chart" in text_of(r)
    assert not (await call(mcp, tool, {"question": "q?", **args})).is_error


async def test_histogram_heatmap_differences_cumulative_buckets_and_blanks_resets(tmp_path):
    service = make_service(tmp_path)
    mcp = build_mcp(service, "http://ui")
    # Prometheus classic counters, le = 0.1, 1, +Inf; the counter resets at the 4th scrape.
    snapshots = [
        [NOW, 1, 3, 4],
        [NOW + MINUTE, 2, 6, 8],
        [NOW + 2 * MINUTE, 2, 7, 12],
        [NOW + 3 * MINUTE, 0, 1, 1],
    ]
    args = {
        "question": "q?",
        "kind": "histogram_heatmap",
        "data": snapshots,
        "bounds": [0.1, 1, None],
        "cumulative": True,
    }
    r = await call(mcp, "plot_data", args)
    assert not r.is_error, text_of(r)
    data = service.panel_data(json.loads(text_of(r))["panel"], width_px=800)
    assert data["row_labels"] == ["<= 0.1", "(0.1, 1]", "(1, inf]"]
    # per-bucket counts [1,2,1] [2,4,2] [2,5,5] [0,1,0]; deltas per interval, the reset a blank
    assert data["cells"] == [[1, 0, None], [2, 1, None], [1, 3, None]]
    assert len(data["column_labels"]) == 3


async def test_histogram_heatmap_refuses_missing_bounds_and_negative_counts(tmp_path):
    mcp = build_mcp(make_service(tmp_path), "http://ui")
    base = {
        "question": "q?",
        "kind": "histogram_heatmap",
        "data": [[NOW, 1, 2], [NOW + MINUTE, -1, 2]],
    }
    r = await call(mcp, "plot_data", base)
    assert r.is_error and "needs bounds" in text_of(r)
    r = await call(mcp, "plot_data", {**base, "bounds": [1, None]})
    assert r.is_error and "negative" in text_of(r) and "cumulative=true" in text_of(r)


def member(name, values, *, unit=None, role=None, start=NOW - 2 * MINUTE, step=MINUTE):
    ts = [start + i * step for i in range(len(values))]
    out = {"name": name, "series": [{"label": name, "ts": ts, "values": values}]}
    return out | ({"unit": unit} if unit else {}) | ({"role": role} if role else {})


async def test_metric_set_is_one_group_of_panels_with_their_own_units_and_stated_n(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    members = [
        member("rate", [1, 2, 3], unit="req/s", role="traffic"),
        {
            "name": "p99",
            "unit": "ms",
            "data": {"ts": [NOW - 2 * MINUTE, NOW - MINUTE, NOW], "ms": [5, None, 7]},
        },
    ]
    r = await call(mcp, "plot_data", {"question": "Is checkout healthy?", "set": members})
    assert not r.is_error, text_of(r)
    out = json.loads(text_of(r))
    assert out["url"].startswith("http://x/#/group/") and out["basis"] == "supplied by caller"
    roles = out["roles"]
    assert roles["rate"]["notes"] == [
        "role: traffic",
        "rate: n=3, missing=0",
        roles["rate"]["notes"][2],
    ]
    assert "step 1m" in roles["rate"]["notes"][2]
    assert "ms: n=2, missing=1" in roles["p99"]["notes"]
    units = {k: svc.workspace.get_panel(v["panel"]).spec["y"]["unit"] for k, v in roles.items()}
    assert units == {"rate": "req/s", "p99": "ms"}
    group = svc.ws.group_get(out["group"])
    assert (group.start_ms, group.end_ms, group.step_ms) == (NOW - 2 * MINUTE, NOW, MINUTE)
    assert all(
        svc.workspace.get_panel(v["panel"]).spec["group"]["id"] == group.id for v in roles.values()
    )
    assert "notes" in out and not any("resampled" in n for n in out["notes"])


async def test_metric_set_with_different_steps_states_each_step_and_does_not_resample(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    members = [member("fast", [1, 2, 3, 4, 5]), member("slow", [9, 8, 7], step=2 * MINUTE)]
    r = await call(mcp, "plot_data", {"question": "q?", "set": members})
    assert not r.is_error, text_of(r)
    out = json.loads(text_of(r))
    assert "step 1m" in out["roles"]["fast"]["notes"][-1]
    assert "step 2m" in out["roles"]["slow"]["notes"][-1]
    assert any("nothing is resampled" in n for n in out["notes"])


@pytest.mark.parametrize(
    ("members", "complaint"),
    [
        ([member(f"m{i}", [1, 2]) for i in range(7)], "over_limit: members per set"),
        ([member("a", [1, 2]), member("a", [3, 4])], "duplicate_label"),
        (
            [
                member("a", [1, 2]),
                {"name": "b", "series": [{"label": "b", "ts": [NOW, NOW - 1], "values": [1, 2]}]},
            ],
            "ts_not_increasing: set member 'b'",
        ),
        ([{"name": "a", "series": SERIES, "data": [[NOW, 1]]}], "exactly one of series or data"),
        ([], "at least one member"),
    ],
)
async def test_bad_metric_set_is_refused_before_anything_is_drawn(tmp_path, members, complaint):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    r = await call(mcp, "plot_data", {"question": "q?", "set": members})
    assert r.is_error
    assert complaint in text_of(r)
    assert svc.workspace.list_panels() == []


def month_starts(count, skip=None):
    stamps = [datetime(2020 + i // 12, i % 12 + 1, 1, tzinfo=UTC) for i in range(count)]
    return [s.isoformat() for i, s in enumerate(stamps) if i != skip]


def monthly_notes(stamps):
    series = [{"label": "orders", "ts": stamps, "values": list(range(len(stamps)))}]
    return parse_metric_set([{"name": "orders", "series": series}], NOW)[0].describe()


def test_monthly_series_states_a_calendar_step_and_no_false_missing_data():
    notes = monthly_notes(month_starts(60))
    assert notes[0] == "orders: n=60, missing=0"
    assert notes[1].startswith("step 1mo,")


def test_a_removed_month_is_one_missing_step_at_that_month():
    notes = monthly_notes(month_starts(60, skip=7))
    assert notes[0] == "orders: n=59, missing=1 (at 2020-08-01)"
    assert notes[1].startswith("step 1mo,")


def test_quarter_and_year_starts_get_their_own_step():
    quarters = [f"{2020 + i // 4}-{i % 4 * 3 + 1:02d}-15T00:00:00+00:00" for i in range(8)]
    years = [f"{2000 + i}-01-01T00:00:00+00:00" for i in range(10)]
    assert monthly_notes(quarters)[1].startswith("step 1q,")
    assert monthly_notes(years)[1].startswith("step 1y,")


def test_hourly_series_keeps_its_fixed_step():
    hours = [f"2024-01-01T{h:02d}:00:00+00:00" for h in range(6)]
    notes = monthly_notes(hours)
    assert notes[0] == "orders: n=6, missing=0" and notes[1].startswith("step 1h,")


async def monthly_panel(tmp_path, stamps):
    svc = make_service(tmp_path)
    series = [{"label": "orders", "ts": stamps, "values": list(range(len(stamps)))}]
    group = svc.plot_metric_set("monthly?", [{"name": "orders", "series": series}])
    panel = group.roles[0].panel
    return group, svc.panel_data(panel, width_px=800)


async def test_complete_monthly_panel_states_step_1mo_and_no_no_data_caveat(tmp_path):
    group, data = await monthly_panel(tmp_path, month_starts(60))
    assert group.calendar_step == "1mo"
    assert data["dataset"]["calendar_step"] == "1mo"
    assert data["effective_step_ms"] == data["dataset"]["step_ms"]
    assert "gaps" not in data["caveats"]
    assert [c for c in data["located"] if c["code"] == "missing_data"] == []


async def test_monthly_panel_with_a_removed_month_has_one_gap_located_at_that_month(tmp_path):
    _, data = await monthly_panel(tmp_path, month_starts(60, skip=7))
    (missing,) = [c for c in data["located"] if c["code"] == "missing_data"]
    (span,) = missing["where"]["spans"]
    gone = int(datetime(2020, 8, 1, tzinfo=UTC).timestamp() * 1000)
    assert span[0] < gone <= span[1]
    assert "gaps" not in data["caveats"]  # the located caveat replaces the unlocated one


async def test_supplied_rug_marks_exactly_the_steps_without_a_value_and_states_n_and_missing(
    tmp_path,
):
    """t2e5.10: caller data has no source semantics. Its rug is the caller's n and missing per
    series: a leading null is missing (not 'not seen yet'), nothing is settling, no samples."""
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    data = {
        "ts": [NOW - 3 * MINUTE, NOW - 2 * MINUTE, NOW - MINUTE, NOW],
        "cats": [None, 1, None, 3],
        "dogs": [4, 5, 6, 7],
    }
    r = await call(mcp, "plot_data", {"question": "q?", "data": data})
    assert not r.is_error, text_of(r)
    assert json.loads(text_of(r))["series"] == ["cats: n=2, missing=2", "dogs: n=4, missing=0"]
    d = svc.panel_data("p1", width_px=800)
    (rug,) = d["bucket_state"]  # dogs is complete: no row
    assert rug["ts"] == data["ts"]
    assert rug["state"] == [2, 0, 2, 0]  # EMPTY, OK: never ABSENT before the first value
    assert all(f == 128 for f in rug["flags"])  # SUPPLIED
    (missing,) = [c for c in d["located"] if c["code"] == "missing_data"]
    assert missing["message"] == (
        '{series="cats"}: no value supplied at 2 of 4 steps (n=2, missing=2).'
    )
    assert [list(span) for span in missing["where"]["spans"]] == [
        [NOW - 4 * MINUTE, NOW - 3 * MINUTE],
        [NOW - 2 * MINUTE, NOW - MINUTE],
    ]
    assert not any(c["code"] == "companion_dropped" for c in d["located"])
    assert "settling" not in d["caveats"] and "gaps" not in d["caveats"]
    assert "missing_data" in d["caveats"]


async def test_complete_supplied_series_draw_no_rug(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    r = await call(mcp, "plot_data", {"question": "q?", "series": SERIES[:1]})
    assert json.loads(text_of(r))["series"] == ["cats: n=3, missing=0"]
    d = svc.panel_data("p1", width_px=800)
    assert d["bucket_state"] == [] and "missing_data" not in d["caveats"]


async def test_plot_csv_states_n_and_missing_from_its_empty_cells(tmp_path):
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    csv = f"ts,a,b\n{NOW - 2 * MINUTE},1,4\n{NOW - MINUTE},2,\n{NOW},3,6\n"
    r = await call(mcp, "plot_csv", {"question": "q?", "csv": csv})
    assert not r.is_error, text_of(r)
    assert json.loads(text_of(r))["series"] == ["a: n=3, missing=0", "b: n=2, missing=1"]
    (rug,) = svc.panel_data("p1", width_px=800)["bucket_state"]
    assert rug["state"] == [0, 2, 0]


async def test_plot_data_ratio_scale_is_for_bars_only(tmp_path):
    mcp = build_mcp(make_service(tmp_path), "http://x")
    r = await call(
        mcp,
        "plot_data",
        {
            "question": "q?",
            "data": [2.0, 0.5],
            "labels": ["a", "b"],
            "kind": "bar",
            "scale": "ratio",
        },
    )
    assert not r.is_error, text_of(r)
    r = await call(mcp, "plot_data", {"question": "q?", "series": SERIES, "scale": "ratio"})
    assert r.is_error and "bar kinds only" in text_of(r)
