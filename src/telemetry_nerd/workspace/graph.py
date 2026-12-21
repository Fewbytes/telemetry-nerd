"""The debugging graph (design-docs/debugging-toolchain.md section 3): `node` and `edge` rows in
the workspace SQLite file, keyed by the ids of the objects they stand for. Every write is checked
as a whole and rolled back if it leaves the graph unsound, so the checks never need to be
remembered by the caller."""

from __future__ import annotations

import json
import sqlite3
from collections.abc import Callable
from dataclasses import dataclass
from typing import Literal, get_args

from telemetry_nerd.sqlite_db import SqliteDB

NodeKind = Literal["symptom", "hypothesis", "assumption", "finding", "evidence", "gap"]
Relation = Literal["supports", "refutes", "depends_on", "explains", "blocked_by"]
GraphStatus = Literal[
    "recorded", "proposed", "assumed", "confirmed", "refuted", "inconclusive", "stale"
]

NODE_KINDS: tuple[str, ...] = get_args(NodeKind)
RELATIONS: tuple[str, ...] = get_args(Relation)

# Which statuses a kind may hold; the first is the status a new node starts with. Only claims
# (hypotheses, assumptions) are judged: the rest are recorded things.
_STATUSES: dict[str, tuple[str, ...]] = {
    "hypothesis": ("proposed", "confirmed", "refuted", "inconclusive", "stale"),
    "assumption": ("assumed", "confirmed", "refuted", "stale"),
    "symptom": ("recorded",),
    "finding": ("recorded",),
    "evidence": ("recorded",),
    "gap": ("recorded",),
}

# relation -> (kinds allowed at `from`, kinds allowed at `to`)
_ENDPOINTS: dict[str, tuple[frozenset[str], frozenset[str]]] = {
    "supports": (
        frozenset({"finding", "evidence"}),
        frozenset({"hypothesis", "assumption", "finding"}),  # a plot or query backs the finding
    ),
    "refutes": (
        frozenset({"finding", "evidence"}),
        frozenset({"hypothesis", "assumption", "finding", "evidence"}),  # refuting a refutation
    ),
    "depends_on": (frozenset({"hypothesis", "assumption"}), frozenset({"assumption"})),
    "explains": (frozenset({"hypothesis"}), frozenset({"symptom", "hypothesis"})),
    "blocked_by": (frozenset({"hypothesis", "assumption"}), frozenset({"gap"})),
}

# Kinds the object store already holds under the same name, so a caller need not repeat them.
_OBJECT_KINDS = frozenset({"hypothesis", "finding", "gap"})

# A node a refuted dependency invalidates; judged or settled nodes are left alone.
_STALEABLE = ("proposed", "assumed", "confirmed", "inconclusive")


class GraphError(ValueError):
    """A graph write was refused; the message says what to change."""


@dataclass(frozen=True)
class GraphNode:
    id: str
    kind: str
    status: str


@dataclass(frozen=True)
class GraphEdge:
    from_id: str
    to_id: str
    relation: str


@dataclass(frozen=True)
class GraphView:
    nodes: list[GraphNode]
    edges: list[GraphEdge]
    problems: list[str]


class GraphStore:
    def __init__(self, con: SqliteDB, scope: Callable[[], str] = lambda: "w1") -> None:
        self._db = con
        self._scope = scope

    def link(
        self,
        from_id: str,
        to_id: str,
        relation: str,
        from_kind: str | None = None,
        to_kind: str | None = None,
        to_status: str | None = None,
    ) -> GraphView:
        """Add the edge (a repeat is a no-op), creating either node on first mention, and set
        `to_status` on the target. A node's kind is `*_kind`, else the one it already has, else
        its object's kind (hypothesis, finding, gap). A target that becomes refuted marks every
        node depending on it, directly or through other nodes, `stale`. Refused, with nothing
        changed, when it leaves the graph with a problem (see `problems`)."""
        if relation not in RELATIONS:
            raise GraphError(f"relation must be one of {', '.join(RELATIONS)}; got {relation!r}")
        self._db.execute("SAVEPOINT graph_link")
        try:
            frm = self._node_kind(from_id, from_kind)
            to = self._node_kind(to_id, to_kind)
            allowed_from, allowed_to = _ENDPOINTS[relation]
            if frm not in allowed_from or to not in allowed_to:
                raise GraphError(
                    f"{relation} links {_kinds(allowed_from)} to {_kinds(allowed_to)}; "
                    f"got {from_id} ({frm}) to {to_id} ({to})"
                )
            self._db.execute(
                "INSERT OR IGNORE INTO edge (workspace, from_id, to_id, relation)"
                " VALUES (?, ?, ?, ?)",
                (self._scope(), from_id, to_id, relation),
            )
            if to_status is not None:
                self._set_status(to_id, to, to_status)
            if problems := self.problems():
                raise GraphError("; ".join(problems))
        except BaseException:
            self._db.execute("ROLLBACK TO graph_link")
            raise
        finally:
            self._db.execute("RELEASE graph_link")
        return self.view()

    def view(self) -> GraphView:
        wid = self._scope()
        nodes = [
            GraphNode(*row)
            for row in self._db.execute(
                "SELECT id, kind, status FROM node WHERE workspace = ? ORDER BY id", (wid,)
            )
        ]
        edges = [
            GraphEdge(*row)
            for row in self._db.execute(
                "SELECT from_id, to_id, relation FROM edge WHERE workspace = ?"
                " ORDER BY from_id, to_id, relation",
                (wid,),
            )
        ]
        return GraphView(nodes, edges, self.problems())

    def problems(self) -> list[str]:
        """What is unsound in the graph now; empty when sound."""
        wid = self._scope()
        pairs = self._db.execute("SELECT from_id, to_id FROM edge WHERE workspace = ?", (wid,))
        found = _cycles([(a, b) for a, b in pairs])
        found += [
            f"{h} is confirmed but nothing supports it: add a supports edge or change its status"
            for (h,) in self._db.execute(
                "SELECT id FROM node WHERE workspace = ? AND status = 'confirmed'"
                " AND kind = 'hypothesis' AND NOT EXISTS (SELECT 1 FROM edge"
                " WHERE workspace = node.workspace AND to_id = node.id AND relation = 'supports')"
                " ORDER BY id",
                (wid,),
            )
        ]
        found += [
            f"{h} is confirmed but {src} refutes it and nothing refutes {src}: "
            f"refute {src} with a finding, or change the status"
            for h, src in self._db.execute(
                "SELECT n.id, r.from_id FROM node n JOIN edge r ON r.workspace = n.workspace"
                " AND r.to_id = n.id AND r.relation = 'refutes'"
                " WHERE n.workspace = ? AND n.status = 'confirmed' AND n.kind = 'hypothesis'"
                " AND NOT EXISTS (SELECT 1 FROM edge a WHERE a.workspace = n.workspace"
                " AND a.to_id = r.from_id AND a.relation = 'refutes')"
                " ORDER BY n.id, r.from_id",
                (wid,),
            )
        ]
        found += [
            f"{n} depends_on {a}, which is refuted: depend on another assumption, or mark {n} stale"
            for n, a in self._db.execute(
                "SELECT e.from_id, e.to_id FROM edge e"
                " JOIN node f ON f.workspace = e.workspace AND f.id = e.from_id"
                " JOIN node t ON t.workspace = e.workspace AND t.id = e.to_id"
                " WHERE e.workspace = ? AND e.relation = 'depends_on' AND t.status = 'refuted'"
                " AND f.status NOT IN ('refuted', 'stale') ORDER BY e.from_id, e.to_id",
                (wid,),
            )
        ]
        return found

    def _node_kind(self, node_id: str, given: str | None) -> str:
        """The node's kind, creating it (in its kind's first status) if the graph lacks it."""
        wid = self._scope()
        row = self._db.execute(
            "SELECT kind FROM node WHERE workspace = ? AND id = ?", (wid, node_id)
        ).fetchone()
        if row is not None:
            if given is not None and given != row[0]:
                raise GraphError(f"{node_id} is already a {row[0]}, not a {given}")
            return row[0]
        kind = given if given is not None else self._object_kind(node_id)
        if kind not in NODE_KINDS:
            raise GraphError(f"kind must be one of {', '.join(NODE_KINDS)}; got {kind!r}")
        self._db.execute(
            "INSERT INTO node (workspace, id, kind, status) VALUES (?, ?, ?, ?)",
            (wid, node_id, kind, _STATUSES[kind][0]),
        )
        return kind

    def _object_kind(self, node_id: str) -> str:
        row = self._db.execute("SELECT kind FROM objects WHERE id = ?", (node_id,)).fetchone()
        if row is None or row[0] not in _OBJECT_KINDS:
            raise GraphError(
                f"{node_id} is not in the graph and is not a hypothesis, finding or gap: "
                f"pass its kind ({', '.join(NODE_KINDS)})"
            )
        return row[0]

    def _set_status(self, node_id: str, kind: str, status: str) -> None:
        if status not in _STATUSES[kind]:
            raise GraphError(
                f"the status of kind {kind} is one of {', '.join(_STATUSES[kind])}; got {status!r}"
            )
        wid = self._scope()
        self._db.execute(
            "UPDATE node SET status = ? WHERE workspace = ? AND id = ?", (status, wid, node_id)
        )
        if status == "refuted":
            marks = ", ".join("?" * len(_STALEABLE))
            self._db.execute(
                "WITH RECURSIVE dependents(id) AS ("
                " SELECT from_id FROM edge WHERE workspace = ? AND relation = 'depends_on'"
                " AND to_id = ?"
                " UNION SELECT e.from_id FROM edge e JOIN dependents d ON e.to_id = d.id"
                " WHERE e.workspace = ? AND e.relation = 'depends_on')"
                " UPDATE node SET status = 'stale' WHERE workspace = ?"
                f" AND status IN ({marks}) AND id IN (SELECT id FROM dependents)",
                (wid, node_id, wid, wid, *_STALEABLE),
            )


def _kinds(kinds: frozenset[str]) -> str:
    return "/".join(sorted(kinds))


def _cycles(edges: list[tuple[str, str]]) -> list[str]:
    """One message per node that can reach itself."""
    out: dict[str, list[str]] = {}
    for a, b in edges:
        out.setdefault(a, []).append(b)
    cyclic = []
    for start in sorted(out):
        seen: set[str] = set()
        todo = list(out[start])
        while todo:
            n = todo.pop()
            if n == start:
                cyclic.append(f"{start} is on a cycle: the graph must stay acyclic, remove a link")
                break
            if n not in seen:
                seen.add(n)
                todo.extend(out.get(n, ()))
    return cyclic


_EVIDENCE_LIST_RELATIONS = (("evidence_for", "supports"), ("evidence_against", "refutes"))


def migrate_evidence_lists(con: sqlite3.Connection) -> None:
    """Move the `evidence_for` / `evidence_against` id lists stored on hypothesis objects into
    `supports` / `refutes` edges from finding nodes, then empty the lists. Idempotent: a
    hypothesis whose lists are already empty is left alone."""
    rows = con.execute(
        "SELECT id, workspace, data FROM objects WHERE kind = 'hypothesis'"
        " AND json_array_length(data, '$.evidence_for')"
        " + json_array_length(data, '$.evidence_against') > 0"
    ).fetchall()
    if not rows:
        return
    con.execute("BEGIN IMMEDIATE")
    try:
        for obj_id, workspace, data in rows:
            h = json.loads(data)
            con.execute(
                "INSERT OR IGNORE INTO node (workspace, id, kind, status) VALUES (?, ?, ?, ?)",
                (workspace, obj_id, "hypothesis", _STATUSES["hypothesis"][0]),
            )
            for field, relation in _EVIDENCE_LIST_RELATIONS:
                for finding_id in h[field]:
                    con.execute(
                        "INSERT OR IGNORE INTO node (workspace, id, kind, status)"
                        " VALUES (?, ?, ?, ?)",
                        (workspace, finding_id, "finding", _STATUSES["finding"][0]),
                    )
                    con.execute(
                        "INSERT OR IGNORE INTO edge (workspace, from_id, to_id, relation)"
                        " VALUES (?, ?, ?, ?)",
                        (workspace, finding_id, obj_id, relation),
                    )
                h[field] = []
            con.execute("UPDATE objects SET data = ? WHERE id = ?", (json.dumps(h), obj_id))
        con.execute("COMMIT")
    except BaseException:
        con.execute("ROLLBACK")
        raise
