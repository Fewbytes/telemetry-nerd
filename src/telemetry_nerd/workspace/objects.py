"""Reasoning objects stored as JSON rows in one table. Soft deletes only."""

from __future__ import annotations

from collections.abc import Callable
from typing import Literal, TypeVar

from pydantic import BaseModel

from telemetry_nerd.model.errors import NotFound
from telemetry_nerd.model.time import now_ms
from telemetry_nerd.sqlite_db import SqliteDB
from telemetry_nerd.workspace.graph import GraphStore
from telemetry_nerd.workspace.models import (
    Annotation,
    AnnotationIn,
    CodeNode,
    Finding,
    FindingIn,
    Gap,
    GapIn,
    Hypothesis,
    HypothesisLink,
    HypothesisScope,
    HypothesisStatus,
    Message,
    PanelGroup,
    Stance,
    Thread,
    TimeSpan,
    Verdict,
)
from telemetry_nerd.workspace.registry import open_thread_ids, wrong_workspace

M = TypeVar("M", bound=BaseModel)


class ObjectStore:
    """Inserts and listings belong to the scoped workspace; get by id reaches any workspace
    (ids are global); updates are refused outside the object's own workspace."""

    def __init__(
        self,
        con: SqliteDB,
        new_id: Callable[[str], str],
        clock: Callable[[], int] = now_ms,
        scope: Callable[[], str] = lambda: "w1",
    ) -> None:
        self._db = con
        self._new_id = new_id
        self._clock = clock
        self._scope = scope
        self._graph = GraphStore(con, scope)

    def owner(self, obj_id: str) -> str | None:
        """The workspace `obj_id` lives in; None when there is no such object."""
        row = self._db.execute("SELECT workspace FROM objects WHERE id = ?", (obj_id,)).fetchone()
        return row[0] if row is not None else None

    def _require_here(self, obj_id: str) -> None:
        wid = self.owner(obj_id)
        if wid is not None and wid != self._scope():
            raise wrong_workspace(self._db, obj_id, wid)

    # generic ------------------------------------------------------------
    def _insert(self, kind: str, obj: BaseModel, anchor: str | None) -> None:
        self._db.execute(
            "INSERT INTO objects (id, kind, anchor, deleted, created_at_ms, data, workspace) "
            "VALUES (?, ?, ?, 0, ?, ?, ?)",
            (obj.id, kind, anchor, obj.created_at_ms, obj.model_dump_json(), self._scope()),
        )

    def _update(self, obj: BaseModel) -> None:
        self._require_here(obj.id)
        if isinstance(obj, Hypothesis):
            # the lists are read from graph edges (`_with_evidence`); a stored copy would go stale
            obj = obj.model_copy(update={"evidence_for": [], "evidence_against": []})
        self._db.execute(
            "UPDATE objects SET data = ?, deleted = ? WHERE id = ?",
            (obj.model_dump_json(), int(bool(getattr(obj, "deleted", False))), obj.id),
        )

    def _get(self, kind: str, model: type[M], obj_id: str) -> M:
        row = self._db.execute(
            "SELECT data FROM objects WHERE id = ? AND kind = ?", (obj_id, kind)
        ).fetchone()
        if row is None:
            raise NotFound(f"{kind} {obj_id} not found")
        return model.model_validate_json(row[0])

    def _list(
        self,
        kind: str,
        model: type[M],
        anchor: str | None = None,
        include_deleted: bool = True,
        scoped: bool = True,
    ) -> list[M]:
        sql = "SELECT data FROM objects WHERE kind = ?"
        args: list = [kind]
        if scoped:
            sql += " AND workspace = ?"
            args.append(self._scope())
        if anchor is not None:
            sql += " AND anchor = ?"
            args.append(anchor)
        if not include_deleted:
            sql += " AND deleted = 0"
        sql += " ORDER BY created_at_ms, CAST(substr(id, 2) AS INTEGER), rowid"
        return [model.model_validate_json(r[0]) for r in self._db.execute(sql, args)]

    # annotations --------------------------------------------------------
    def create_annotation(self, data: AnnotationIn, author: str) -> Annotation:
        a = Annotation(
            **data.model_dump(), id=self._new_id("a"), author=author, created_at_ms=self._clock()
        )
        self._insert("annotation", a, a.panel)
        return a

    def get_annotation(self, obj_id: str) -> Annotation:
        return self._get("annotation", Annotation, obj_id)

    def list_annotations(
        self, panel: str | None = None, include_deleted: bool = False
    ) -> list[Annotation]:
        return self._list("annotation", Annotation, panel, include_deleted)

    def delete_annotation(self, obj_id: str) -> Annotation:
        a = self.get_annotation(obj_id).model_copy(update={"deleted": True})
        self._update(a)
        return a

    # hypotheses ---------------------------------------------------------
    def create_hypothesis(
        self, statement: str, author: str, scope: HypothesisScope | None = None
    ) -> Hypothesis:
        now = self._clock()
        h = Hypothesis(
            id=self._new_id("h"),
            statement=statement.strip(),
            author=author,
            scope=scope,
            created_at_ms=now,
            updated_at_ms=now,
        )
        self._insert("hypothesis", h, None)
        return h

    def get_hypothesis(self, obj_id: str) -> Hypothesis:
        return self._with_evidence(self._get("hypothesis", Hypothesis, obj_id))

    def _with_evidence(self, h: Hypothesis) -> Hypothesis:
        """`evidence_for` / `evidence_against` are the finding nodes with a `supports` /
        `refutes` edge to the hypothesis, in the order linked, in the hypothesis's workspace."""
        rows = self._db.execute(
            "SELECT e.from_id, e.relation FROM edge e JOIN objects o ON o.id = e.to_id"
            " AND o.workspace = e.workspace JOIN node n ON n.workspace = e.workspace"
            " AND n.id = e.from_id AND n.kind = 'finding'"
            " WHERE e.to_id = ? AND e.relation IN ('supports', 'refutes') ORDER BY e.rowid",
            (h.id,),
        ).fetchall()
        return h.model_copy(
            update={
                "evidence_for": [f for f, rel in rows if rel == "supports"],
                "evidence_against": [f for f, rel in rows if rel == "refutes"],
            }
        )

    def set_hypothesis_status(
        self,
        obj_id: str,
        status: HypothesisStatus,
        alternatives_considered: str | None = None,
        status_reason: str | None = None,
    ) -> tuple[str, Hypothesis]:
        """Set the status; `status_reason` replaces the stored one (None clears it: a reason
        belongs to the status it was given with)."""
        h = self.get_hypothesis(obj_id)
        change: dict = {
            "status": status,
            "updated_at_ms": self._clock(),
            "status_reason": status_reason,
        }
        if alternatives_considered is not None:
            change["alternatives_considered"] = alternatives_considered
        updated = h.model_copy(update=change)
        updated = Hypothesis.model_validate(updated.model_dump())  # re-validate status
        self._update(updated)
        return h.status, updated

    def set_hypothesis_hidden(
        self, obj_id: str, hidden: bool, reason: str | None = None
    ) -> Hypothesis:
        """Put a hypothesis aside (or bring it back): never a verdict, never deleted, evidence
        links keep working (fygk). `reason` is stored only while hidden (cleared on unhide, like
        `status_reason` belongs to the status it was given with); re-hiding an already-hidden
        one without a new reason keeps the one it already had, rather than silently wiping it."""
        h = self.get_hypothesis(obj_id)
        stored_reason = (reason if reason is not None else h.hidden_reason) if hidden else None
        updated = h.model_copy(
            update={
                "hidden": hidden,
                "hidden_reason": stored_reason,
                "updated_at_ms": self._clock(),
            }
        )
        self._update(updated)
        return updated

    def link_evidence(
        self, obj_id: str, finding_id: str, stance: Literal["for", "against"]
    ) -> Hypothesis:
        if stance not in ("for", "against"):
            raise ValueError(f"stance must be 'for' or 'against', got {stance!r}")
        self.get_hypothesis(obj_id)
        self._require_here(obj_id)
        relation = "supports" if stance == "for" else "refutes"
        self._graph.link(finding_id, obj_id, relation, from_kind="finding")
        return self.get_hypothesis(obj_id)

    def link_finding_to_hypothesis(
        self, hypothesis_id: str, finding_id: str, stance: Stance
    ) -> bool:
        """Add `stance` towards the hypothesis to an existing finding, in both the finding and the
        hypothesis's evidence edges. Refused when the finding already takes the opposite stance
        on it. Returns False (nothing changed) when that very link exists."""
        f = self.get_finding(finding_id)
        self.get_hypothesis(hypothesis_id)
        current = f.stance_on(hypothesis_id)
        if current == stance:
            return False
        if current is not None:
            raise ValueError(
                f"{finding_id} is already {current} {hypothesis_id}: a finding cannot be both "
                "for and against the same hypothesis"
            )
        self.link_evidence(hypothesis_id, finding_id, stance)
        links = [*f.hypotheses, HypothesisLink(id=hypothesis_id, stance=stance)]
        self._update(f.model_copy(update={"hypotheses": links}))
        return True

    def list_hypotheses(self) -> list[Hypothesis]:
        return [self._with_evidence(h) for h in self._list("hypothesis", Hypothesis)]

    # findings -----------------------------------------------------------
    def create_finding(
        self,
        data: FindingIn,
        author: str,
        evidence_flags: list[dict] | None = None,
        scope_check: dict | None = None,
        source_flags: list[dict] | None = None,
    ) -> Finding:
        f = Finding(
            **data.model_dump(),
            id=self._new_id("f"),
            author=author,
            created_at_ms=self._clock(),
            evidence_flags=evidence_flags or [],
            scope_check=scope_check,
            source_flags=source_flags or [],
        )
        self._insert("finding", f, data.answers_panel)
        return f

    def get_finding(self, obj_id: str) -> Finding:
        return self._get("finding", Finding, obj_id)

    def set_verdict(self, obj_id: str, verdict: Verdict, comment: str | None) -> Finding:
        f = self.get_finding(obj_id)
        updated = Finding.model_validate(
            {**f.model_dump(), "verdict": verdict, "verdict_comment": comment}
        )
        self._update(updated)
        return updated

    def list_findings(self) -> list[Finding]:
        return self._list("finding", Finding)

    # gaps ---------------------------------------------------------------
    def create_gap(self, data: GapIn, author: str) -> Gap:
        g = Gap(
            **data.model_dump(), id=self._new_id("g"), author=author, created_at_ms=self._clock()
        )
        self._insert("gap", g, None)
        return g

    def list_gaps(self) -> list[Gap]:
        return self._list("gap", Gap)

    # threads ------------------------------------------------------------
    def create_thread(self, anchor: str | None, selection: TimeSpan | None, author: str) -> Thread:
        t = Thread(
            id=self._new_id("t"),
            anchor=anchor,
            selection=selection,
            author=author,
            created_at_ms=self._clock(),
        )
        self._insert("thread", t, anchor)
        return t

    def add_message(self, thread_id: str, text: str, author: str) -> Message:
        self._get("thread", Thread, thread_id)
        self._require_here(thread_id)  # a message joins its thread's workspace
        m = Message(
            id=self._new_id("m"),
            thread=thread_id,
            author=author,
            text=text.strip(),
            created_at_ms=self._clock(),
        )
        self._insert("message", m, thread_id)
        return m

    def get_thread(self, obj_id: str) -> Thread:
        t = self._get("thread", Thread, obj_id)
        # get by id is global: the thread's messages come with it from any workspace
        messages = self._list("message", Message, obj_id, scoped=False)
        return t.model_copy(update={"messages": messages})

    def list_threads(self, anchor: str | None = None) -> list[Thread]:
        return [self.get_thread(t.id) for t in self._list("thread", Thread, anchor)]

    def open_threads(self) -> list[Thread]:
        """Live threads whose last message is the user's, newest first (open_thread_ids)."""
        return [self.get_thread(tid) for tid in open_thread_ids(self._db, self._scope())]

    # code nodes (tier-2 runs) ------------------------------------------
    def create_code(
        self,
        code: str,
        inputs: list[str],
        author: str,
        timeout_s: float | None = None,
        rerun_of: str | None = None,
    ) -> CodeNode:
        c = CodeNode(
            id=self._new_id("c"),
            code=code,
            inputs=list(inputs),
            author=author,
            created_at_ms=self._clock(),
            timeout_s=timeout_s,
            rerun_of=rerun_of,
        )
        self._insert("code", c, None)
        return c

    def get_code(self, obj_id: str) -> CodeNode:
        return self._get("code", CodeNode, obj_id)

    def finish_code(self, obj_id: str, **fields) -> CodeNode:
        """Record a run's outcome (the only update a code node gets)."""
        c = self.get_code(obj_id)
        if c.status != "running":
            raise ValueError(f"code node {obj_id} already finished ({c.status})")
        updated = CodeNode.model_validate(
            {**c.model_dump(), **fields, "finished_at_ms": self._clock()}
        )
        self._update(updated)
        return updated

    def list_code(self) -> list[CodeNode]:
        return self._list("code", CodeNode)

    # panel groups (bead czt.3) -----------------------------------------
    def create_group(self, **fields) -> PanelGroup:
        g = PanelGroup(id=self._new_id("pg"), created_at_ms=self._clock(), **fields)
        self._insert("panel_group", g, None)
        return g

    def get_group(self, obj_id: str) -> PanelGroup:
        return self._get("panel_group", PanelGroup, obj_id)

    def set_group(self, g: PanelGroup) -> PanelGroup:
        self._update(g)
        return g

    def list_groups(self) -> list[PanelGroup]:
        return self._list("panel_group", PanelGroup)
