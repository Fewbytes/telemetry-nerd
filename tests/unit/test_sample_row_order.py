"""Sample datasets keep the row order of a matrix (zk0j): a cell reads back where it was put."""

from __future__ import annotations

import itertools

import pytest

from telemetry_nerd.datasets.db import open_duckdb
from telemetry_nerd.datasets.store import DatasetStore, Lineage

from .fakes import make_service


def _store(path):
    counter = itertools.count(1)
    return DatasetStore(open_duckdb(path), lambda p: f"{p}{next(counter)}", clock=lambda: 7)


def _put(store, columns, row_labels):
    return store.put_samples(
        source="inline",
        expr="matrix",
        columns=columns,
        lineage=Lineage(producer={"kind": "inline"}),
        row_labels=row_labels,
    )


def _matrix(n):
    # every cell distinct, so a swapped pair of rows is visible; labels are not in sort order
    cols = {f"c{c}": [float(r * n + c) + 0.5 for r in range(n)] for c in range(n)}
    rows = [f"r{n - r}" for r in range(n)]
    return cols, rows


@pytest.mark.parametrize("n", [5, 100])
def test_a_matrix_reads_back_cell_for_cell_and_row_labels_in_order(tmp_path, n):
    store = _store(tmp_path / "s.duckdb")
    cols, rows = _matrix(n)
    for _ in range(5):  # a sort that is stable by luck would not stay lucky
        meta = _put(store, cols, rows)
        _, got = store.get_samples(meta.id)
        assert list(got) == list(cols)
        assert got == cols
        assert store.get_sample_row_labels(meta.id) == rows


def test_year_labelled_spearman_matrices_keep_their_diagonal(tmp_path):
    svc = make_service(tmp_path)
    years = ["2020", "2021", "2022", "2023", "2024"]
    matrix = [
        [1.0 if r == c else round(0.1 * (r * 5 + c) + 0.013, 3) for c in range(5)] for r in range(5)
    ]
    shown = svc.plot_heatmap("q?", matrix, columns=years, labels=years)
    data = svc.panel_data(shown.panel.id, width_px=800)
    assert data["row_labels"] == years
    assert data["cells"] == matrix


def test_rows_stored_before_row_ix_existed_are_backfilled_in_insertion_order(tmp_path):
    path = tmp_path / "old.duckdb"
    store = _store(path)
    cols, rows = _matrix(5)
    meta = _put(store, cols, rows)
    con = store._con
    con.execute("UPDATE sample_values SET row_ix = NULL")  # what a pre-migration row looks like
    con.close()
    reopened = _store(path)  # open_duckdb re-runs the migrations
    assert reopened.get_samples(meta.id)[1] == cols
    assert reopened.get_sample_row_labels(meta.id) == rows
