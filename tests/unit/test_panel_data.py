import pytest

from telemetry_nerd.model.errors import NotFound
from telemetry_nerd.workspace.db import open_workspace_db
from telemetry_nerd.workspace.panel_data import PanelDataStore, PanelSeries, PanelTable


def _table(source: str = "inline", value: float = 2.0) -> PanelTable:
    return PanelTable(
        source=source,
        provenance="supplied by caller: not evidence about a system",
        series=(PanelSeries("latency", (0, 60_000), (1.0, value)),),
        semantics={"post_gap_increase_spike": True},
    )


def test_panel_table_survives_reopen_with_provenance_and_semantics(tmp_path):
    PanelDataStore(open_workspace_db(tmp_path / "w.db")).put("p1", _table())
    assert PanelDataStore(open_workspace_db(tmp_path / "w.db")).get("p1") == _table()


def test_putting_again_replaces_the_panels_table(tmp_path):
    store = PanelDataStore(open_workspace_db(tmp_path / "w.db"))
    store.put("p1", _table(value=2.0))
    store.put("p1", _table(source="prom", value=9.0))
    assert store.get("p1") == _table(source="prom", value=9.0)


def test_panel_without_a_table_is_not_found(tmp_path):
    store = PanelDataStore(open_workspace_db(tmp_path / "w.db"))
    with pytest.raises(NotFound, match="p7"):
        store.get("p7")


def test_series_with_mismatched_lengths_is_refused():
    with pytest.raises(ValueError, match="one value per timestamp"):
        PanelSeries("latency", (0, 60_000), (1.0,))
