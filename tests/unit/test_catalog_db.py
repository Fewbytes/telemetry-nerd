"""catalog.db: its own file, schema version, migration out of workspace.db and normalisation of
older catalogs (telemetry-nerd-t2e5.3, telemetry-nerd-or56)."""

import json
import sqlite3

import pytest

from telemetry_nerd.catalog.db import CATALOG_SCHEMA_VERSION, CATALOG_TABLES, open_catalog_db
from telemetry_nerd.catalog.store import CatalogStore
from telemetry_nerd.core.events import EventLog
from telemetry_nerd.workspace.db import open_workspace_db


def _tables(path, prefix="catalog_") -> set[str]:
    con = sqlite3.connect(path)
    try:
        return {
            r[0]
            for r in con.execute("SELECT name FROM sqlite_master WHERE type = 'table'")
            if r[0].startswith(prefix)
        }
    finally:
        con.close()


def _version(path) -> int:
    con = sqlite3.connect(path)
    try:
        return con.execute("PRAGMA user_version").fetchone()[0]
    finally:
        con.close()


def test_catalog_lives_in_its_own_file_beside_the_workspace(tmp_path):
    db = open_workspace_db(tmp_path / "workspace.db")
    db.execute(
        "INSERT INTO catalog_metrics (source, metric, first_seen_ms, last_seen_ms) "
        "VALUES ('s', 'up', 1, 1)"
    )
    db.close()
    assert _tables(tmp_path / "catalog.db") == set(CATALOG_TABLES)
    # what points at workspace objects stays with them
    assert _tables(tmp_path / "workspace.db") == {
        "catalog_findings",
        "catalog_binding_gaps",
        "catalog_proposals",
    }
    assert _version(tmp_path / "catalog.db") == CATALOG_SCHEMA_VERSION
    cat = open_catalog_db(tmp_path / "catalog.db")
    assert CatalogStore(cat).has_metric("s", "up")
    cat.close()


def test_a_catalog_write_rolls_back_with_its_event(tmp_path):
    """The catalog is attached to the workspace connection: one transaction spans both files."""
    db = open_workspace_db(tmp_path / "workspace.db")
    log = EventLog(db, clock=lambda: 5)
    with pytest.raises(RuntimeError), log.transaction():
        db.execute(
            "INSERT INTO catalog_metrics (source, metric, first_seen_ms, last_seen_ms) "
            "VALUES ('s', 'up', 1, 1)"
        )
        log.append("user", "catalog.claimed", "up", {})
        raise RuntimeError("boom")
    assert db.execute("SELECT COUNT(*) FROM catalog_metrics").fetchone()[0] == 0
    assert log.since(0) == []
    db.close()


LEGACY = """
CREATE TABLE catalog_metrics (source TEXT NOT NULL, metric TEXT NOT NULL,
  first_seen_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL,
  present INTEGER NOT NULL DEFAULT 1, PRIMARY KEY (source, metric));
CREATE TABLE catalog_claims (source TEXT NOT NULL, metric TEXT NOT NULL, field TEXT NOT NULL,
  origin TEXT NOT NULL, value TEXT NOT NULL, confidence REAL NOT NULL, verified_by TEXT,
  citation TEXT, ts_ms INTEGER NOT NULL, PRIMARY KEY (source, metric, field, origin));
CREATE TABLE catalog_bindings (level TEXT NOT NULL, source TEXT NOT NULL, kind TEXT NOT NULL,
  key TEXT NOT NULL, origin TEXT NOT NULL, confidence REAL NOT NULL,
  retracted INTEGER NOT NULL DEFAULT 0, roles TEXT NOT NULL, join_on TEXT NOT NULL, basis TEXT,
  ts_ms INTEGER NOT NULL, PRIMARY KEY (level, source, kind, key, origin));
INSERT INTO catalog_metrics VALUES
  ('s', 'req_seconds_bucket', 10, 50, 1), ('s', 'req_seconds_count', 20, 40, 1),
  ('s', 'req_seconds_sum', 20, 40, 1), ('s', 'inflight', 10, 50, 1),
  ('s', 'odd_bucket', 10, 50, 1);
INSERT INTO catalog_claims VALUES
  ('s', 'inflight', 'type', 'rule', '"gauge"', 0.5, NULL, NULL, 10),
  ('s', 'odd_bucket', 'type', 'user', '"counter"', 1.0, NULL, NULL, 10);
INSERT INTO catalog_bindings VALUES
  ('catalog', 's', 'littles_law', 'api', 'user', 1.0, 0,
   '{"arrival_rate": null, "in_flight": "inflight", "latency": "req_seconds_bucket"}',
   '[]', NULL, 60),
  ('catalog', 's', 'littles_law', 'odd', 'user', 1.0, 0,
   '{"arrival_rate": null, "in_flight": "inflight", "latency": "odd_bucket"}', '[]', NULL, 60),
  ('workspace', '', 'littles_law', 'ds', 'user', 1.0, 0,
   '{"arrival_rate": null, "in_flight": "d1", "latency": "d2_bucket"}', '[]', NULL, 60);
"""
LEGACY_FINDINGS = """
CREATE TABLE catalog_findings (source TEXT NOT NULL, metric TEXT NOT NULL, kind TEXT NOT NULL,
  finding_id TEXT NOT NULL, PRIMARY KEY (source, metric, kind));
INSERT INTO catalog_findings VALUES ('s', 'inflight', 'negative', 'f3');
"""


def _legacy_workspace(path):
    con = sqlite3.connect(path)
    con.executescript(LEGACY + LEGACY_FINDINGS)
    con.close()


def _roles(db, key):
    (roles,) = db.execute("SELECT roles FROM catalog_bindings WHERE key = ?", (key,)).fetchone()
    return json.loads(roles)


def test_an_existing_workspace_catalog_moves_to_catalog_db(tmp_path):
    _legacy_workspace(tmp_path / "workspace.db")
    db = open_workspace_db(tmp_path / "workspace.db")
    assert _tables(tmp_path / "workspace.db") == {
        "catalog_findings",
        "catalog_binding_gaps",
        "catalog_proposals",
    }
    names = [r[0] for r in db.execute("SELECT metric FROM catalog_metrics ORDER BY metric")]
    assert names == [
        "inflight",
        "odd_bucket",
        "req_seconds",  # added by the normalisation below
        "req_seconds_bucket",
        "req_seconds_count",
        "req_seconds_sum",
    ]
    # columns the old table lacked take their defaults
    assert db.execute("SELECT DISTINCT is_family FROM catalog_metrics").fetchall() == [(0,)]
    assert db.execute("SELECT finding_id FROM catalog_findings").fetchall() == [("f3",)]
    db.close()
    # reopening moves nothing twice and changes nothing
    again = open_workspace_db(tmp_path / "workspace.db")
    assert again.execute("SELECT COUNT(*) FROM catalog_metrics").fetchone()[0] == 6
    again.close()


def test_older_catalog_names_the_histogram_base_and_bindings_point_at_it(tmp_path):
    _legacy_workspace(tmp_path / "workspace.db")
    db = open_workspace_db(tmp_path / "workspace.db")
    store = CatalogStore(db)
    entry = store.entry("s", "req_seconds")
    assert entry.fields["type"].value == "histogram"
    assert entry.fields["histogram_family"].value == [
        "req_seconds_bucket",
        "req_seconds_sum",
        "req_seconds_count",
    ]
    (first, last) = db.execute(
        "SELECT first_seen_ms, last_seen_ms FROM catalog_metrics WHERE metric = 'req_seconds'"
    ).fetchone()
    assert (first, last) == (10, 50)
    assert _roles(db, "api")["latency"] == "req_seconds"
    # a user typed odd_bucket a counter and there is no odd_count: not a histogram, kept
    assert _roles(db, "odd")["latency"] == "odd_bucket"
    assert not store.has_metric("s", "odd")
    # workspace-level roles are dataset ids, not metric names
    assert _roles(db, "ds")["latency"] == "d2_bucket"
    db.close()


def test_opening_a_version_0_catalog_normalises_it_once(tmp_path):
    path = tmp_path / "catalog.db"
    con = sqlite3.connect(path)
    con.executescript(LEGACY)
    con.close()
    assert _version(path) == 0
    cat = open_catalog_db(path)
    assert _roles(cat, "api")["latency"] == "req_seconds"
    assert CatalogStore(cat).has_metric("s", "req_seconds")
    cat.close()
    assert _version(path) == CATALOG_SCHEMA_VERSION
    # a user who now rebinds to the bucket on purpose is not rewritten at the next open
    con = sqlite3.connect(path)
    con.execute(
        "UPDATE catalog_bindings SET roles = ? WHERE key = 'api'",
        (json.dumps({"arrival_rate": None, "in_flight": "inflight", "latency": "x_bucket"}),),
    )
    con.commit()
    con.close()
    cat = open_catalog_db(path)
    assert _roles(cat, "api")["latency"] == "x_bucket"
    cat.close()


def test_a_newer_catalog_is_refused(tmp_path):
    path = tmp_path / "catalog.db"
    con = sqlite3.connect(path)
    con.execute(f"PRAGMA user_version = {CATALOG_SCHEMA_VERSION + 1}")
    con.close()
    with pytest.raises(RuntimeError, match="newer"):
        open_catalog_db(path)
