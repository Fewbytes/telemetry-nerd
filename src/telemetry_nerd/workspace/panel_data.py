"""The table each panel draws, kept by the UI layer in workspace.db.

Separate from the DatasetStore (compute): no query cache, derived datasets or lineage here, only
what the panel shows and where it came from. Nothing reads this store yet; panels still draw
from `Panel.dataset_ids` until their readers move over (card telemetry-nerd-t2e5.1 follow-ups).
"""

from __future__ import annotations

import json
from dataclasses import dataclass

from telemetry_nerd.model.errors import NotFound
from telemetry_nerd.sqlite_db import SqliteDB


@dataclass(frozen=True)
class PanelSeries:
    label: str
    ts_ms: tuple[int, ...]
    values: tuple[float, ...]

    def __post_init__(self) -> None:
        if len(self.ts_ms) != len(self.values):
            raise ValueError(
                f"series {self.label!r} has {len(self.ts_ms)} timestamps but "
                f"{len(self.values)} values; give one value per timestamp"
            )


@dataclass(frozen=True)
class PanelTable:
    """`source` names where the values came from (a connected source, or "inline" for values the
    caller supplied); `provenance` is the sentence the panel shows about them; `semantics` holds
    source flags that shape how values read (as DatasetMeta.semantics_flags does)."""

    source: str
    provenance: str
    series: tuple[PanelSeries, ...]
    semantics: dict[str, bool]


class PanelDataStore:
    def __init__(self, db: SqliteDB) -> None:
        self._db = db

    def put(self, panel_id: str, table: PanelTable) -> None:
        """Store `table` as what `panel_id` draws, replacing any earlier one."""
        self._db.execute(
            "INSERT INTO panel_data (panel_id, source, provenance, semantics, series) "
            "VALUES (?, ?, ?, ?, ?) ON CONFLICT (panel_id) DO UPDATE SET "
            "source = excluded.source, provenance = excluded.provenance, "
            "semantics = excluded.semantics, series = excluded.series",
            (
                panel_id,
                table.source,
                table.provenance,
                json.dumps(table.semantics),
                json.dumps([[s.label, s.ts_ms, s.values] for s in table.series]),
            ),
        )

    def get(self, panel_id: str) -> PanelTable:
        """The table `panel_id` draws. Raises NotFound when none was stored for it."""
        row = self._db.execute(
            "SELECT source, provenance, semantics, series FROM panel_data WHERE panel_id = ?",
            (panel_id,),
        ).fetchone()
        if row is None:
            raise NotFound(f"no table stored for panel {panel_id}")
        source, provenance, semantics, series = row
        return PanelTable(
            source=source,
            provenance=provenance,
            series=tuple(
                PanelSeries(label, tuple(ts), tuple(vs)) for label, ts, vs in json.loads(series)
            ),
            semantics=json.loads(semantics),
        )
