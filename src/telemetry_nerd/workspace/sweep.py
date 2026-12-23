"""The reference sweep behind deleting a workspace (bead m8fh; spec 2026-10-03 "Delete").

Ids are global (spec D3), so a workspace's panels, objects and datasets can be referenced from
outside it. `plan` reads what deleting `wid` would touch, without writing:

- **owned**: the ids of its panels and objects (findings, hypotheses, gaps, code nodes, ...).
- **cited_by**: rows outside the workspace that cite an owned id: another workspace's panel,
  object or graph edge, or a lesson / catalog proposal (global, whatever workspace they came
  from). They do not block a confirmed delete (delete is delete): graph edges in other
  workspaces to an owned id are removed with it; a citation inside another row's content
  stays as a dangling id. The confirm prompt names them so the user knows what will break.
- **datasets**: DuckDB datasets are global. A dataset the workspace references (a panel draws
  it, an object or event names it) is removed only when nothing outside the workspace
  references it (another workspace's panel, object, edge or event, a lesson or proposal) and
  it is not a parent of a dataset that stays; otherwise it is kept.

`delete_rows` then removes the workspace's rows and the catalog's dedupe pointers to its
findings and binding gaps (`catalog_findings`, `catalog_binding_gaps`: a later scan raises a
fresh one in the workspace it runs in). Catalog claims, lessons and proposals are never
deleted. The caller runs it inside one SQLite transaction.
"""

from __future__ import annotations

import json
from collections.abc import Iterable, Iterator, Mapping, Sequence
from dataclasses import dataclass

from telemetry_nerd.sqlite_db import SqliteDB

#: citing rows named in the confirm prompt; the rest are counted
CITED_SHOWN = 10


def _strings(value: object) -> Iterator[str]:
    """Every string inside a decoded JSON value (ids are always whole string values)."""
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for v in value.values():
            yield from _strings(v)
    elif isinstance(value, list):
        for v in value:
            yield from _strings(v)


def _json_strings(*texts: str | None) -> set[str]:
    out: set[str] = set()
    for text in texts:
        if text is None:
            continue
        try:
            out.update(_strings(json.loads(text)))
        except ValueError:
            out.add(text)  # a plain column value (anchor, object_id), not JSON
    return out


@dataclass(frozen=True)
class SweepPlan:
    workspace: str
    owned: frozenset[str]
    code_nodes: tuple[str, ...]
    datasets_removed: tuple[str, ...]
    datasets_kept: tuple[str, ...]
    cited_by: tuple[str, ...]

    def citations(self) -> str:
        """The citing rows for the confirm prompt; '' when nothing outside cites it."""
        if not self.cited_by:
            return ""
        shown = "; ".join(self.cited_by[:CITED_SHOWN])
        more = len(self.cited_by) - CITED_SHOWN
        return (
            f"objects outside it cite its objects and will point at nothing ({shown}"
            + (f"; and {more} more" if more > 0 else "")
            + ")"
        )


def plan(con: SqliteDB, wid: str, lineage: Mapping[str, Sequence[str]]) -> SweepPlan:
    """What deleting `wid` would remove, keep and break (see the module docstring).
    `lineage` maps every dataset id to its parents."""
    owned: set[str] = set()
    code_nodes: list[str] = []
    mine: set[str] = set()  # every id-like string the workspace's rows mention
    for pid, spec, dataset_ids in con.execute(
        "SELECT id, spec, dataset_ids FROM panels WHERE workspace = ?", (wid,)
    ):
        owned.add(pid)
        mine |= _json_strings(spec, dataset_ids)
    for oid, kind, anchor, data in con.execute(
        "SELECT id, kind, anchor, data FROM objects WHERE workspace = ? ORDER BY rowid", (wid,)
    ):
        owned.add(oid)
        if kind == "code":
            code_nodes.append(oid)
        mine |= _json_strings(data)
        if anchor is not None:
            mine.add(anchor)
    # events name the datasets the workspace queried, drawn or not (dataset.created, query)
    for object_id, payload in con.execute(
        "SELECT object_id, payload FROM events WHERE workspace = ?", (wid,)
    ):
        mine |= _json_strings(payload)
        if object_id is not None:
            mine.add(object_id)

    cited_by: list[str] = []
    elsewhere: set[str] = set()  # id-like strings outside the workspace

    def note(referrer: str, where: str, strings: set[str]) -> None:
        elsewhere.update(strings)
        if hits := sorted(strings & owned):
            cited_by.append(f"{referrer} in {where} cites {', '.join(hits)}")

    for pid, other, spec, dataset_ids in con.execute(
        "SELECT id, workspace, spec, dataset_ids FROM panels WHERE workspace != ?", (wid,)
    ):
        note(pid, other, _json_strings(spec, dataset_ids))
    for oid, other, anchor, data in con.execute(
        "SELECT id, workspace, anchor, data FROM objects WHERE workspace != ? ORDER BY rowid",
        (wid,),
    ):
        note(oid, other, _json_strings(data) | ({anchor} if anchor is not None else set()))
    for other, frm, to, relation in con.execute(
        "SELECT workspace, from_id, to_id, relation FROM edge WHERE workspace != ?", (wid,)
    ):
        note(f"graph edge {frm} {relation} {to}", other, {frm, to})
    # another workspace's history cites nothing, but a dataset it queried or made stays
    for object_id, payload in con.execute(
        "SELECT object_id, payload FROM events WHERE workspace != ?", (wid,)
    ):
        elsewhere.update(_json_strings(payload))
        if object_id is not None:
            elsewhere.add(object_id)
    for table, what in (("lessons", "lesson"), ("catalog_proposals", "catalog proposal")):
        for oid, data in con.execute(f"SELECT id, data FROM {table}"):
            note(f"{what} {oid}", "the retrospective", _json_strings(data))

    removed = (mine & lineage.keys()) - elsewhere
    while True:  # a parent of a dataset that stays stays too
        needed = {p for d, ps in lineage.items() if d not in removed for p in ps} & removed
        if not needed:
            break
        removed -= needed
    kept = (mine & lineage.keys()) - removed
    return SweepPlan(
        workspace=wid,
        owned=frozenset(owned),
        code_nodes=tuple(code_nodes),
        datasets_removed=tuple(sorted(removed, key=_id_order)),
        datasets_kept=tuple(sorted(kept, key=_id_order)),
        cited_by=tuple(cited_by),
    )


def _id_order(i: str) -> tuple[str, int]:
    head = i.rstrip("0123456789")
    tail = i[len(head) :]
    return head, int(tail) if tail else -1


def _ids(values: Iterable[str]) -> str:
    return json.dumps(sorted(values))


def delete_rows(con: SqliteDB, wid: str, owned: Iterable[str]) -> dict[str, int]:
    """Delete workspace `wid`'s rows and the catalog's pointers to its objects; the caller
    holds the transaction. Returns row counts per table (catalog pointers included)."""
    ids = _ids(owned)
    counts: dict[str, int] = {}
    for key, sql, params in (
        ("catalog_findings",
         "DELETE FROM catalog_findings WHERE finding_id IN (SELECT value FROM json_each(?))",
         (ids,)),
        ("catalog_binding_gaps",
         "DELETE FROM catalog_binding_gaps WHERE gap_id IN (SELECT value FROM json_each(?))",
         (ids,)),
        ("panel_data",
         "DELETE FROM panel_data WHERE panel_id IN (SELECT id FROM panels WHERE workspace = ?)",
         (wid,)),
        ("panels", "DELETE FROM panels WHERE workspace = ?", (wid,)),
        ("objects", "DELETE FROM objects WHERE workspace = ?", (wid,)),
        ("graph_nodes", "DELETE FROM node WHERE workspace = ?", (wid,)),
        ("graph_edges", "DELETE FROM edge WHERE workspace = ?", (wid,)),
        ("graph_edges_elsewhere",
         ("DELETE FROM edge WHERE from_id IN (SELECT value FROM json_each(?))"
          " OR to_id IN (SELECT value FROM json_each(?))"),
         (ids, ids)),
        ("events", "DELETE FROM events WHERE workspace = ?", (wid,)),
        ("workspaces", "DELETE FROM workspaces WHERE id = ?", (wid,)),
    ):  # fmt: skip
        counts[key] = con.execute(sql, params).rowcount
    return counts
