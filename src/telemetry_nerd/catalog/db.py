"""catalog.db: the learned catalog in its own SQLite file (telemetry-nerd-t2e5.3), so it can be
versioned, copied and shared apart from a workspace.

The file carries a schema version (`PRAGMA user_version`, telemetry-nerd-or56). Opening an
older catalog normalises it to the current version:

- v1: catalogs learned before classic histogram bases were catalogued (6gp) name only the
  members X_bucket/X_sum/X_count. The base X gets the entry and rule claims learn gives it
  today, and an accepted binding whose role names X_bucket names the histogram X instead.

The workspace daemon ATTACHes the file as schema `catalog` to every workspace connection (see
workspace/db.py), so a store write and its event still commit in one transaction. Tables that
point at workspace objects (findings and gaps raised about catalog entries, retrospective
proposals) stay in workspace.db.
"""

from __future__ import annotations

import json
import sqlite3
from pathlib import Path

from telemetry_nerd.catalog.models import Claim
from telemetry_nerd.catalog.rules import facts_from_claims
from telemetry_nerd.charts.name_facts import facts_from_name
from telemetry_nerd.sqlite_db import SqliteDB

CATALOG_SCHEMA_VERSION = 1

#: catalog tables, in the order they are created and migrated
CATALOG_TABLES = (
    "catalog_metrics",
    "catalog_families",
    "catalog_family_rejections",
    "catalog_claims",
    "catalog_relations",
    "catalog_bindings",
    "catalog_samples",
)

_SCHEMA = """
CREATE TABLE IF NOT EXISTS {s}.catalog_metrics (
    source TEXT NOT NULL,
    metric TEXT NOT NULL,
    first_seen_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL,
    present INTEGER NOT NULL DEFAULT 1,
    family TEXT,
    dimension TEXT,
    is_family INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source, metric)
);
CREATE TABLE IF NOT EXISTS {s}.catalog_families (
    source TEXT NOT NULL,
    template TEXT NOT NULL,
    members INTEGER NOT NULL,
    distinct_dims INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'detected',
    decided_by TEXT,
    basis TEXT,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (source, template)
);
CREATE TABLE IF NOT EXISTS {s}.catalog_family_rejections (
    source TEXT NOT NULL,
    template TEXT NOT NULL,
    decided_by TEXT NOT NULL,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (source, template)
);
CREATE TABLE IF NOT EXISTS {s}.catalog_claims (
    source TEXT NOT NULL,
    metric TEXT NOT NULL,
    field TEXT NOT NULL,
    origin TEXT NOT NULL,
    value TEXT NOT NULL,
    confidence REAL NOT NULL,
    verified_by TEXT,
    citation TEXT,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (source, metric, field, origin)
);
CREATE TABLE IF NOT EXISTS {s}.catalog_relations (
    level TEXT NOT NULL,
    source TEXT NOT NULL,
    subject TEXT NOT NULL,
    kind TEXT NOT NULL,
    object TEXT NOT NULL,
    origin TEXT NOT NULL,
    confidence REAL NOT NULL,
    retracted INTEGER NOT NULL DEFAULT 0,
    params TEXT NOT NULL,
    basis TEXT,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (level, source, subject, kind, object, origin)
);
CREATE TABLE IF NOT EXISTS {s}.catalog_bindings (
    level TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    origin TEXT NOT NULL,
    confidence REAL NOT NULL,
    retracted INTEGER NOT NULL DEFAULT 0,
    roles TEXT NOT NULL,
    join_on TEXT NOT NULL,
    basis TEXT,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (level, source, kind, key, origin)
);
CREATE TABLE IF NOT EXISTS {s}.catalog_samples (
    source TEXT NOT NULL,
    metric TEXT NOT NULL,
    window_ms INTEGER NOT NULL,
    step_ms INTEGER NOT NULL,
    series INTEGER NOT NULL,
    voting INTEGER NOT NULL,
    n INTEGER NOT NULL,
    min REAL,
    max REAL,
    negatives INTEGER NOT NULL,
    increases INTEGER NOT NULL,
    decreases INTEGER NOT NULL,
    resets INTEGER NOT NULL,
    small_decreases INTEGER NOT NULL,
    gauge_voters INTEGER NOT NULL,
    integral INTEGER NOT NULL,
    constant INTEGER NOT NULL,
    verdict TEXT NOT NULL,
    dataset TEXT NOT NULL,
    scanned_ms INTEGER NOT NULL,
    PRIMARY KEY (source, metric)
);
"""

# claims learn gives a classic histogram base (catalog/rules.derive_claims)
_BASE_TYPE = ("histogram", 0.9, "classic histogram base: _bucket/_sum/_count")
_BASE_FAMILY = (0.95, "classic histogram: _bucket/_sum/_count series")
_MEMBERS = ("_bucket", "_sum", "_count")


# columns catalog_metrics gained after it was first created (metric-name families)
_METRIC_COLUMNS = {
    "family": "ALTER TABLE {s}.catalog_metrics ADD COLUMN family TEXT",
    "dimension": "ALTER TABLE {s}.catalog_metrics ADD COLUMN dimension TEXT",
    "is_family": "ALTER TABLE {s}.catalog_metrics ADD COLUMN is_family INTEGER NOT NULL DEFAULT 0",
}


def create_schema(con: sqlite3.Connection, schema: str = "main") -> None:
    """Create the catalog tables in `schema`, or add what an older file lacks (idempotent)."""
    con.executescript(_SCHEMA.format(s=schema))
    have = {row[1] for row in con.execute(f"PRAGMA {schema}.table_info(catalog_metrics)")}
    for column, ddl in _METRIC_COLUMNS.items():
        if column not in have:
            con.execute(ddl.format(s=schema))
    con.execute(
        f"CREATE INDEX IF NOT EXISTS {schema}.catalog_metrics_family "
        "ON catalog_metrics (source, family)"
    )


def schema_version(con: sqlite3.Connection, schema: str = "main") -> int:
    return con.execute(f"PRAGMA {schema}.user_version").fetchone()[0]


def upgrade(con: sqlite3.Connection, schema: str = "main", *, force: bool = False) -> None:
    """Normalise a catalog older than CATALOG_SCHEMA_VERSION and stamp the version. `force`
    reruns every step (each is idempotent): rows just copied in from a workspace.db made before
    catalog.db existed may be older than the file's stamp."""
    version = schema_version(con, schema)
    if version > CATALOG_SCHEMA_VERSION:
        raise RuntimeError(
            f"catalog schema version {version} is newer than this telemetry-nerd supports "
            f"({CATALOG_SCHEMA_VERSION}); upgrade telemetry-nerd"
        )
    if version == CATALOG_SCHEMA_VERSION and not force:
        return
    con.execute("BEGIN IMMEDIATE")
    try:
        if version < 1 or force:
            _histogram_bases(con, schema)
        con.execute(f"PRAGMA {schema}.user_version = {CATALOG_SCHEMA_VERSION}")
        con.execute("COMMIT")
    except BaseException:
        con.execute("ROLLBACK")
        raise


def _histogram_bases(con: sqlite3.Connection, s: str) -> None:
    """v1 (or56): catalogue the base X of every classic histogram whose X_bucket and X_count are
    catalogued, and point accepted bindings at X instead of X_bucket."""
    have = {(src, m) for src, m in con.execute(f"SELECT source, metric FROM {s}.catalog_metrics")}
    for src, metric in sorted(have):
        base = metric.removesuffix("_bucket")
        if base != metric and (src, f"{base}_count") in have:
            _add_base(con, s, src, base, have)
    rows = con.execute(
        f"SELECT level, source, kind, key, origin, roles FROM {s}.catalog_bindings "
        "WHERE level = 'catalog'"
    ).fetchall()
    for level, src, kind, key, origin, roles_json in rows:
        roles = json.loads(roles_json)
        fixed = {r: _histogram_name(con, s, src, m, have) for r, m in roles.items()}
        if fixed == roles:
            continue
        for r, m in fixed.items():
            if m != roles[r]:
                _add_base(con, s, src, m, have)
        con.execute(
            f"UPDATE {s}.catalog_bindings SET roles = ? "
            "WHERE level = ? AND source = ? AND kind = ? AND key = ? AND origin = ?",
            (json.dumps(fixed, sort_keys=True), level, src, kind, key, origin),
        )


def _add_base(con: sqlite3.Connection, s: str, source: str, base: str, have: set) -> None:
    """The entry and rule claims learn gives a classic histogram base X (rules.derive_claims),
    seen when its members were. Nothing if X is already catalogued."""
    if (source, base) in have:
        return
    members = [f"{base}{m}" for m in _MEMBERS]
    first, last, present = con.execute(
        f"SELECT MIN(first_seen_ms), MAX(last_seen_ms), MAX(present) FROM {s}.catalog_metrics "
        "WHERE source = ? AND metric IN (?, ?, ?)",
        (source, *members),
    ).fetchone()
    con.execute(
        f"INSERT INTO {s}.catalog_metrics (source, metric, first_seen_ms, last_seen_ms, present)"
        " VALUES (?, ?, ?, ?, ?)",
        (source, base, first, last, present),
    )
    mtype, conf, why = _BASE_TYPE
    fconf, fwhy = _BASE_FAMILY
    con.executemany(
        f"INSERT OR IGNORE INTO {s}.catalog_claims (source, metric, field, origin, value, "
        "confidence, citation, ts_ms) VALUES (?, ?, ?, 'rule', ?, ?, ?, ?)",
        [
            (source, base, "type", json.dumps(mtype), conf, why, last),
            (source, base, "histogram_family", json.dumps(members), fconf, fwhy, last),
        ],
    )
    have.add((source, base))


def _histogram_name(
    con: sqlite3.Connection, s: str, source: str, metric: str | None, have: set
) -> str | None:
    """X for a role bound to X_bucket of a classic histogram (the rule binding_ops applied on
    every read before or56: X_count is catalogued, or X_bucket's type is histogram or unknown)."""
    if not metric or not metric.endswith("_bucket") or (source, metric) not in have:
        return metric
    base = metric.removesuffix("_bucket")
    if (source, f"{base}_count") in have:
        return base
    claims = [
        Claim(
            field=field,
            value=json.loads(value),
            origin=origin,
            confidence=conf,
            verified_by=vby,
            citation=cite,
            ts_ms=ts,
        )
        for field, value, origin, conf, vby, cite, ts in con.execute(
            "SELECT field, value, origin, confidence, verified_by, citation, ts_ms "
            f"FROM {s}.catalog_claims WHERE source = ? AND metric = ?",
            (source, metric),
        )
    ]
    facts = facts_from_claims(claims) if claims else facts_from_name(metric)
    return base if facts.type in ("histogram", None) else metric


def setup(con: sqlite3.Connection, schema: str = "main") -> None:
    create_schema(con, schema)
    upgrade(con, schema)


def open_catalog_db(path: str | Path) -> SqliteDB:
    """A catalog.db on its own (one connection per thread), created or normalised to the current
    schema version."""
    return SqliteDB(path, setup=setup)
