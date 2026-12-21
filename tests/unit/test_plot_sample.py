"""Windowless sample dataset: caller columns drawn by window marks with no time axis."""

from __future__ import annotations

import pytest

from telemetry_nerd.charts.spec import ChartSpec, Layer, validate
from telemetry_nerd.core.plot_table import (
    PlotReason,
    PlotTableError,
    parse_plot_array,
    parse_plot_columns,
)
from telemetry_nerd.core.service import ChartRejected

from .fakes import make_service

LATENCIES = [float(i % 50) for i in range(1000)]


def test_histogram_of_a_supplied_array_states_n_and_the_bin_rule(tmp_path):
    svc = make_service(tmp_path)
    shown = svc.plot_sample("How are latencies spread?", parse_plot_array(LATENCIES), unit="ms")
    panel = svc.workspace.get_panel(shown.panel.id)
    layer = panel.spec["layers"][0]
    assert layer["mark"] == "histogram" and layer["columns"] == ["values"] and not layer["windows"]
    assert validate(ChartSpec.model_validate(panel.spec), {panel.dataset_ids[0]: 1},
                    {panel.dataset_ids[0]: "samples"}) == []  # fmt: skip

    data = svc.panel_data(panel.id, width_px=800)
    assert data["series"][0]["n"] == 1000 and data["series"][0]["missing"] == 0
    assert sum(data["series"][0]["counts"]) == 1000
    assert "n=1000" in data["text"] and "Freedman-Diaconis" in data["text"]
    assert len(data["edges"]) == len(data["series"][0]["counts"]) + 1
    # the panel notes read caveats; absent, the panel threw and drew nothing
    assert data["caveats"] == [] and data["effective_step_ms"] == 0


def test_compared_columns_share_bins_and_count_nulls_as_missing(tmp_path):
    svc = make_service(tmp_path)
    table = parse_plot_columns({"before": [1, 2, 3, None], "after": [2, 3, 4, 5]})
    shown = svc.plot_sample("Did it shift?", table)
    data = svc.panel_data(shown.panel.id, width_px=800)
    before, after = data["series"]
    assert (before["label"], before["n"], before["missing"]) == ("before", 3, 1)
    assert (after["label"], after["n"], after["missing"]) == ("after", 4, 0)
    assert len(before["counts"]) == len(after["counts"]) == len(data["edges"]) - 1
    assert "before: n=3, missing=1" in data["text"]


def test_a_mark_that_needs_time_windows_cannot_draw_a_sample(tmp_path):
    svc = make_service(tmp_path)
    with pytest.raises(ChartRejected, match="no time axis"):
        svc.plot_sample("q?", parse_plot_array([1.0, 2.0]), mark="percentiles")
    assert svc.workspace.list_panels() == []


def test_a_time_window_on_a_sample_layer_is_rejected():
    spec = ChartSpec(layers=[Layer(mark="histogram", data="d1", columns=["a"],
                                   windows=[{"start_ms": 0, "end_ms": 1}])])  # fmt: skip
    issues = validate(spec, {"d1": 1}, {"d1": "samples"})
    assert "windows" in [i.rule for i in issues]
    assert any("no time axis" in i.message for i in issues)


async def test_a_sample_panel_refuses_rescope_as_fixed_data(tmp_path):
    svc = make_service(tmp_path)
    shown = svc.plot_sample("q?", parse_plot_array(LATENCIES))
    with pytest.raises(ValueError, match="rescope_unsupported_for_mark"):
        await svc.rescope(shown.panel.id, "now-1h", "now")
    meta = svc.datasets.meta(svc.workspace.get_panel(shown.panel.id).dataset_ids[0])
    from telemetry_nerd.core.code_outputs import refuse_requery

    with pytest.raises(ValueError, match="fixed data, not a source query"):
        refuse_requery(meta, "a time-range rescope")


def test_a_10x10_matrix_draws_a_heatmap_with_both_label_sets_and_the_colour_mapping(tmp_path):
    svc = make_service(tmp_path)
    matrix = [[float(10 * r + c) for c in range(10)] for r in range(10)]
    rows = [f"row{r}" for r in range(10)]
    cols = [f"col{c}" for c in range(10)]
    shown = svc.plot_heatmap("Which pairs correlate?", matrix, columns=cols, labels=rows)
    panel = svc.workspace.get_panel(shown.panel.id)
    assert panel.spec["layers"][0]["mark"] == "heatmap"

    data = svc.panel_data(panel.id, width_px=800)
    assert data["row_labels"] == rows and data["column_labels"] == cols
    assert data["cells"][3][4] == 34.0
    assert (data["min"], data["max"]) == (0.0, 99.0)
    assert "linear from 0 (darkest) to 99 (lightest)" in data["legend"]


def test_heatmap_rows_and_columns_default_to_numbered_labels_and_nulls_are_blank(tmp_path):
    svc = make_service(tmp_path)
    shown = svc.plot_heatmap("q?", [[1, None], [3, 4]])
    data = svc.panel_data(shown.panel.id, width_px=800)
    assert data["row_labels"] == ["r0", "r1"] and data["column_labels"] == ["c0", "c1"]
    assert data["cells"] == [[1.0, None], [3.0, 4.0]]
    assert "1 missing cells" in data["legend"]


def test_a_heatmap_wider_or_taller_than_100_is_refused(tmp_path):
    svc = make_service(tmp_path)
    with pytest.raises(PlotTableError, match="limit is 100, received 101") as wide:
        svc.plot_heatmap("q?", [[0.0] * 101])
    assert wide.value.reason is PlotReason.OVER_LIMIT
    with pytest.raises(PlotTableError, match="matrix rows: limit is 100, received 101"):
        svc.plot_heatmap("q?", [[0.0]] * 101)
    assert svc.workspace.list_panels() == []


def test_qq_of_two_columns_of_unequal_length_states_both_n(tmp_path):
    svc = make_service(tmp_path)
    shown = svc.plot_cumulative(
        "Did the shift move the tail?", {"before": [1, 2, 3, 4, 5, 6], "after": [2, 3, None, 5]},
        kind="qq",
    )  # fmt: skip
    panel = svc.workspace.get_panel(shown.panel.id)
    assert panel.spec["layers"][0]["mark"] == "qq"
    data = svc.panel_data(panel.id, width_px=800)
    before, after = data["series"][0]["windows"]
    assert (before["label"], before["n"], before["missing"]) == ("before", 6.0, 0)
    assert (after["label"], after["n"], after["missing"]) == ("after", 3.0, 1)
    assert after["lo"] == after["hi"] == [2.0, 3.0, 5.0] and after["c"] == [1, 1, 1]


@pytest.mark.parametrize("columns", [{"a": [1.0, 2.0]}, {"a": [1.0], "b": [2.0], "c": [3.0]}])
def test_qq_needs_exactly_two_columns(tmp_path, columns):
    svc = make_service(tmp_path)
    with pytest.raises(PlotTableError) as refused:
        svc.plot_cumulative("q?", columns, kind="qq")
    assert refused.value.reason == PlotReason.KIND_SHAPE_MISMATCH
    assert svc.workspace.list_panels() == []


@pytest.mark.parametrize("kind", ["quantile_curve", "ccdf"])
def test_tail_views_draw_an_array_and_refuse_five_columns(tmp_path, kind):
    svc = make_service(tmp_path)
    shown = svc.plot_cumulative("How heavy is the tail?", LATENCIES, kind=kind, unit="ms")
    data = svc.panel_data(shown.panel.id, width_px=800)
    (window,) = data["series"][0]["windows"]
    assert data["mark"] == kind and window["n"] == 1000.0 and sum(window["c"]) == 1000

    five = {f"c{i}": [1.0, 2.0] for i in range(5)}
    with pytest.raises(PlotTableError) as refused:
        svc.plot_cumulative("q?", five, kind=kind)
    assert refused.value.reason == PlotReason.OVER_LIMIT


def test_a_qq_sample_with_three_columns_fails_spec_validation():
    spec = ChartSpec(layers=[Layer(mark="qq", data="d1", columns=["a", "b", "c"])])
    issues = validate(spec, {"d1": 3}, {"d1": "samples"})
    assert any("exactly 2" in i.message for i in issues)


def test_plot_cumulative_draws_a_histogram_of_one_array_and_of_two_columns(tmp_path):
    svc = make_service(tmp_path)
    one = svc.plot_cumulative("How are latencies spread?", LATENCIES, kind="histogram", unit="ms")
    data = svc.panel_data(one.panel.id, width_px=800)
    assert data["series"][0]["n"] == 1000 and sum(data["series"][0]["counts"]) == 1000

    two = svc.plot_cumulative("Did it shift?", {"a": [1, 2, 3, None], "b": [2, 3, 4]}, "histogram")
    a, b = svc.panel_data(two.panel.id, width_px=800)["series"]
    assert (a["n"], a["missing"], b["n"]) == (3, 1, 3)


def test_ecdf_draws_an_array_with_n_stated_and_refuses_five_columns(tmp_path):
    svc = make_service(tmp_path)
    shown = svc.plot_cumulative("What share is under 10 ms?", LATENCIES, kind="ecdf", unit="ms")
    data = svc.panel_data(shown.panel.id, width_px=800)
    (window,) = data["series"][0]["windows"]
    assert data["mark"] == "ecdf" and window["n"] == 1000.0 and sum(window["c"]) == 1000

    for kind in ("histogram", "ecdf"):
        with pytest.raises(PlotTableError) as refused:
            svc.plot_cumulative("q?", {f"c{i}": [1.0, 2.0] for i in range(5)}, kind=kind)
        assert refused.value.reason == PlotReason.OVER_LIMIT


def test_bars_draw_one_labelled_series_sorted_descending_with_null_as_missing(tmp_path):
    svc = make_service(tmp_path)
    shown = svc.plot_bars("Which service errs most?", [3, None, 9], "bar", ["a", "b", "c"])
    data = svc.panel_data(shown.panel.id, width_px=800)
    assert data["kind"] == "bar" and data["order"] == "descending"
    assert data["series"] == [{"label": "values", "rows": [
        {"label": "a", "value": 3.0}, {"label": "b", "value": None}, {"label": "c", "value": 9.0},
    ]}]  # fmt: skip


def test_grouped_bars_keep_the_caller_label_order_in_every_series(tmp_path):
    svc = make_service(tmp_path)
    shown = svc.plot_bars(
        "Before vs after?", {"before": [1, 2], "after": [3, 4]}, "bar_grouped", ["x", "y"]
    )
    data = svc.panel_data(shown.panel.id, width_px=800)
    assert data["order"] == "given"
    assert [(s["label"], [r["label"] for r in s["rows"]]) for s in data["series"]] == [
        ("before", ["x", "y"]), ("after", ["x", "y"])
    ]  # fmt: skip


@pytest.mark.parametrize(
    ("kind", "data", "labels", "reason"),
    [
        ("bar", [1.0] * 51, [f"l{i}" for i in range(51)], PlotReason.OVER_LIMIT),
        ("bar", [1.0, 2.0], None, PlotReason.MISSING_LABEL),
        ("bar", [1.0, 2.0], ["a", " "], PlotReason.MISSING_LABEL),
        ("bar_grouped", {f"s{i}": [1.0] for i in range(5)}, ["a"], PlotReason.OVER_LIMIT),
        ("bar_grouped", {"only": [1.0]}, ["a"], PlotReason.KIND_SHAPE_MISMATCH),
        ("bar", {"a": [1.0], "b": [2.0]}, ["x"], PlotReason.KIND_SHAPE_MISMATCH),
    ],
)
def test_bars_refuse_what_cannot_be_drawn_honestly(tmp_path, kind, data, labels, reason):
    svc = make_service(tmp_path)
    with pytest.raises(PlotTableError) as refused:
        svc.plot_bars("q?", data, kind, labels)
    assert refused.value.reason == reason
    assert svc.workspace.list_panels() == []


def test_ratio_bars_are_declared_and_drawn_from_1_on_a_log_axis_with_whiskers(tmp_path):
    """hdy7: a ratio is declared by the caller (scale="ratio"), never guessed; the panel spec
    stores baseline 1 on a log scale (graphing guide 3 'Ratio vs baseline', 4) and the payload
    says so, with each row's interval."""
    svc = make_service(tmp_path)
    shown = svc.plot_bars(
        "How did each unit change 2021 to 2024?",
        {"2024/2021": [1.8, 0.6], "2023/2021": [1.2, None]},
        "bar_grouped",
        ["north", "south"],
        scale="ratio",
        intervals={"2024/2021": [[1.5, 2.1], None]},
    )
    panel = svc.workspace.get_panel(shown.panel.id)
    bar = panel.spec["layers"][0]["bar"]
    assert (bar["baseline"], bar["scale"]) == (1.0, "log")
    assert validate(ChartSpec.model_validate(panel.spec), {panel.dataset_ids[0]: 1},
                    {panel.dataset_ids[0]: "samples"}) == []  # fmt: skip
    data = svc.panel_data(panel.id, width_px=800)
    assert data["scale"] == "ratio"
    assert data["series"][0]["rows"] == [
        {"label": "north", "value": 1.8, "lo": 1.5, "hi": 2.1},
        {"label": "south", "value": 0.6},
    ]
    plain = svc.plot_bars("How many?", [3, 9], "bar", ["a", "b"])
    assert svc.panel_data(plain.panel.id, width_px=800)["scale"] == "linear"


@pytest.mark.parametrize(
    ("data", "intervals", "reason", "says"),
    [
        ([1.5, 0.0], None, PlotReason.NOT_POSITIVE, "row 1 (b) is 0"),
        ([1.5, -2.0], None, PlotReason.NOT_POSITIVE, "values > 0"),
        ([1.5, 2.0], {"values": [[1.6, 2.0], None]}, PlotReason.BAD_INTERVAL, "does not hold"),
        ([1.5, 2.0], {"values": [[0.0, 2.0], None]}, PlotReason.NOT_POSITIVE, "lo > 0"),
        ([1.5, 2.0], {"other": [None, None]}, PlotReason.BAD_INTERVAL, "does not have"),
        ([1.5, 2.0], {"values": [None]}, PlotReason.BAD_INTERVAL, "one [lo, hi] or null per row"),
    ],
)
def test_ratio_bars_refuse_values_a_log_axis_cannot_draw(tmp_path, data, intervals, reason, says):
    svc = make_service(tmp_path)
    with pytest.raises(PlotTableError) as refused:
        svc.plot_bars("q?", data, "bar", ["a", "b"], scale="ratio", intervals=intervals)
    assert refused.value.reason == reason
    assert says in str(refused.value)
    assert svc.workspace.list_panels() == []


def test_amount_bars_take_intervals_but_refuse_an_unknown_scale(tmp_path):
    svc = make_service(tmp_path)
    shown = svc.plot_bars(
        "q?", [-2.0, 3.0], "bar", ["a", "b"], intervals={"values": [[-3, -1], None]}
    )
    rows = svc.panel_data(shown.panel.id, width_px=800)["series"][0]["rows"]
    assert rows[0] == {"label": "a", "value": -2.0, "lo": -3.0, "hi": -1.0}
    with pytest.raises(PlotTableError):
        svc.plot_bars("q?", [1.0], "bar", ["a"], scale="log")


def test_a_sample_panel_without_a_unit_gets_no_catalog_warning(tmp_path):
    svc = make_service(tmp_path)
    shown = svc.plot_heatmap("q?", [[1, 2], [3, 4]])
    panel = svc.workspace.get_panel(shown.panel.id)
    dataset_id = panel.dataset_ids[0]
    issues = validate(
        ChartSpec.model_validate(panel.spec), {dataset_id: 1}, {dataset_id: "samples"}
    )
    assert issues == []
