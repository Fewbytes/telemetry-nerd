"""Create, list, switch, update and delete workspaces; reopening re-attaches recorded sources
(spec "Switch" and "Sources on reopen", D6/D8). Deleting is the reference sweep of
`workspace.sweep` (bead m8fh)."""

from __future__ import annotations

import asyncio
import json
import logging
import webbrowser
from collections.abc import Awaitable, Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass

from telemetry_nerd.core.events import Actor, EventLog
from telemetry_nerd.datasets.store import DatasetStore
from telemetry_nerd.sources.registry import SourceRegistry
from telemetry_nerd.sources.spec import SourceSpec
from telemetry_nerd.sqlite_db import SqliteDB
from telemetry_nerd.workspace import sweep
from telemetry_nerd.workspace.registry import (
    QUESTION_MAX,
    TITLE_MAX,
    WorkspaceInfo,
    WorkspaceRegistry,
)
from telemetry_nerd.workspace.scope import ActiveWorkspace
from telemetry_nerd.workspace.store import WorkspaceStore

_log = logging.getLogger(__name__)

OPEN_THREADS_SHOWN = 10

Connect = Callable[..., Awaitable[dict]]


@dataclass(frozen=True)
class DeleteDeps:
    """What a workspace delete sweeps besides the registry: its SQLite rows, the global
    datasets, its kernel and its run directories."""

    db: SqliteDB
    datasets: DatasetStore
    #: stop workspace `wid`'s kernel (if one is live)
    stop_kernel: Callable[[str], Awaitable[None]]
    #: remove code node `node`'s run directory (if any)
    remove_run_dir: Callable[[str], None]


class WorkspaceOps:
    def __init__(
        self,
        registry: WorkspaceRegistry,
        active: ActiveWorkspace,
        log: EventLog,
        sources: SourceRegistry,
        connect: Connect,
        open_threads: Callable[[], list[dict]],
        panels: WorkspaceStore,
        delete_deps: DeleteDeps | None = None,
    ) -> None:
        self._registry = registry
        self._delete_deps = delete_deps
        # ids a delete is sweeping: switching to or unarchiving one is refused meanwhile
        self._deleting: set[str] = set()
        self._panels = panels
        self._active = active
        self._log = log
        self._sources = sources
        self._connect = connect  # TelemetryService.source_connect
        self._open_threads = open_threads  # in the current workspace scope
        # one restore per source name at a time: concurrent switches would probe it twice
        self._restoring: dict[str, asyncio.Lock] = {}

    async def create(self, title: str, question: str | None, actor: Actor) -> dict:
        info = self._registry.create(title, question)
        return await self.switch(info.id, actor, created=True)

    @contextmanager
    def in_charts(self) -> Iterator[None]:
        """Run the enclosed calls pinned to the Charts workspace (created on first use), so an
        ad-hoc chart lands there while the active workspace stays as it is."""
        with self._active.using(self._registry.ensure_charts().id):
            yield

    def reveal_charts_panel(self, panel_id: str, url: str) -> None:
        """Bring the browser to Charts panel `panel_id`: an open UI tab follows `#/charts/<id>`,
        else the daemon opens `url` (best effort, as the OAuth login does). Only the view moves:
        the active workspace and the Charts workspace's opened_at_ms stay as they are."""
        if self._active.subscriber_count:
            self._active.notify({"kind": "view", "hash": f"#/charts/{panel_id}"})
            return
        try:
            webbrowser.open(url)
        except webbrowser.Error:
            pass

    async def promote(self, panel_id: str, actor: Actor) -> dict:
        """Open an investigation seeded with a copy of Charts panel `panel_id`, and switch to it.

        The workspace question is the panel's question. The copy keeps the panel's datasets, so
        a source-metric panel stays re-queryable; the original stays on the Charts page."""
        panel = self._panels.get_panel(panel_id)
        owner = self._registry.get(self._panels.owner(panel_id) or "")
        if owner.kind != "charts":
            raise ValueError(
                f"{panel_id} is not on the Charts page; only a charts panel is promoted"
            )
        info = self._registry.create(panel.question[:TITLE_MAX], panel.question[:QUESTION_MAX])
        with self._active.using(info.id), self._log.transaction():
            copy = self._panels.create_panel(panel.question, panel.spec, panel.dataset_ids)
            self._log.append(
                actor, "panel.created", copy.id,
                {"question": copy.question, "promoted_from": panel_id},
            )  # fmt: skip
        return {**await self.switch(info.id, actor, created=True), "panel": copy.id}

    async def switch(self, wid: str, actor: Actor, created: bool = False) -> dict:
        info = self._registry.get(wid)  # NotFound
        self._refuse_deleting(wid)
        previous = self._active.active
        if wid == previous and not created:
            return await self._result(info, previous, restore=False)
        if info.archived:
            info = self._registry.update(wid, archived=False)
        with self._active.using(wid):
            self._log.append(
                actor,
                "workspace.opened",
                wid,
                {"title": info.title, "question": info.question, "created": created,
                 "from": previous},
            )  # fmt: skip
        self._registry.mark_opened(wid)
        self._active.set_active(wid)
        # before the restore: a slow or cancelled restore must not delay or skip the UI frame
        self._notify()
        result = await self._result(self._registry.get(wid), previous)
        return {**result, "created": True} if created else result

    def update(
        self,
        wid: str,
        *,
        title: str | None = None,
        question: str | None = None,
        archived: bool | None = None,
        actor: Actor,
    ) -> WorkspaceInfo:
        if archived and self._registry.get(wid).kind == "charts":
            raise ValueError("the Charts workspace is persistent and cannot be archived")
        if archived and wid == self._active.active:
            raise ValueError(
                f"{wid} is the active workspace and cannot be archived: switch to another "
                "one first (workspace_create or workspace_switch)"
            )
        self._refuse_deleting(wid)
        before = self._registry.get(wid)
        info = self._registry.update(wid, title=title, question=question, archived=archived)
        changed = {
            k: v
            for k, v in (("title", info.title), ("question", info.question),
                         ("archived", info.archived))
            if v != getattr(before, k)
        }  # fmt: skip
        if changed:
            with self._active.using(wid):
                self._log.append(actor, "workspace.updated", wid, changed)
            self._notify()
        return info

    async def delete(self, wid: str, *, confirm: str | None, actor: Actor) -> dict:
        """Delete archived workspace `wid` for good, with the reference sweep of
        `workspace.sweep`: its private datasets, run directories and kernel go, datasets used
        elsewhere stay; catalog pointers to its findings and gaps and graph edges to its
        objects are dropped (claims never are). What else cites it does not stop a confirmed
        delete: the citations dangle, and the confirm prompt names them. Irreversible, so
        `confirm` must repeat the id. An interrupted delete leaves the workspace archived and listed:
        running it again finishes the job (every step skips what is already gone)."""
        info = self._registry.get(wid)  # NotFound
        if info.kind == "charts":
            raise ValueError("the Charts workspace is persistent and cannot be deleted")
        if wid == self._active.active:
            raise ValueError(
                f"{wid} is the active workspace and cannot be deleted: switch to another one "
                "first, then archive it"
            )
        if not info.archived:
            raise ValueError(
                f"{wid} is not archived: archive it first (workspace_update archived=true); "
                "only an archived workspace can be deleted"
            )
        self._refuse_deleting(wid)
        deps = self._delete_deps
        if deps is None:
            raise ValueError("workspace delete is not available in this daemon")
        if confirm != wid:
            cited = sweep.plan(deps.db, wid, deps.datasets.lineage()).citations()
            raise ValueError(
                f"deleting {wid} {info.title!r} is irreversible"
                + (f"; {cited}" if cited else "")
                + f": pass confirm={wid!r} to go ahead"
            )
        self._deleting.add(wid)
        try:
            plan = sweep.plan(deps.db, wid, deps.datasets.lineage())
            await deps.stop_kernel(wid)
            for node in plan.code_nodes:
                deps.remove_run_dir(node)
            datasets = deps.datasets.delete(plan.datasets_removed)
            # the rows, catalog pointers and the event commit together; the event lands in
            # the active workspace (the deleted one has no history left to hold it)
            with self._active.using(self._active.active), self._log.transaction():
                now = self._registry.get(wid)
                if not now.archived or wid == self._active.active:
                    raise ValueError(f"{wid} was reopened while it was being deleted; kept")
                rows = sweep.delete_rows(deps.db, wid, plan.owned)
                removed = {
                    "panels": rows["panels"], "objects": rows["objects"],
                    "events": rows["events"], "datasets": datasets,
                    "run_dirs": len(plan.code_nodes),
                    "catalog_pointers": rows["catalog_findings"] + rows["catalog_binding_gaps"],
                    "edges_elsewhere": rows["graph_edges_elsewhere"],
                }  # fmt: skip
                self._log.append(
                    actor, "workspace.deleted", wid, {"title": info.title, "removed": removed}
                )
        finally:
            self._deleting.discard(wid)
        self._notify()
        return {
            "deleted": wid,
            "title": info.title,
            "removed": removed,
            "datasets_kept": list(plan.datasets_kept),
            "cited_by": list(plan.cited_by[: sweep.CITED_SHOWN]),
            "cited_by_total": len(plan.cited_by),
        }

    def _refuse_deleting(self, wid: str) -> None:
        if wid in self._deleting:
            raise ValueError(f"{wid} is being deleted")

    def list(self, include_archived: bool = False, limit: int | None = 20) -> dict:
        rows = self._registry.list(include_archived)
        shown = rows if limit is None else rows[:limit]
        return {
            "active": self._active.active,
            "workspaces": [i.to_dict() for i in shown],
            "more": len(rows) - len(shown),
        }

    # sources (D8) -------------------------------------------------------
    def note_source(self, name: str) -> None:
        """Record that the current workspace queried `name` with its current spec (last
        write wins: a reconfigured source updates the record). Sources without a runtime
        spec (settings-owned, e.g. default) are not recorded."""
        spec = self._sources.spec(name)
        if spec is None or name == "default":
            return
        self._registry.note_source(self._active(), name, json.loads(spec.model_dump_json()))

    async def restore_sources(self, wid: str) -> list[dict]:
        out = []
        for name, raw in self._registry.sources(wid).items():
            lock = self._restoring.setdefault(name, asyncio.Lock())
            async with lock:
                out.append(await self._restore(name, raw))
        return out

    def source_states(self, wid: str) -> list[dict]:
        """The recorded sources' state, without connecting anything (no network)."""
        return [
            self._state(name, raw)
            or {
                "name": name,
                "status": "disconnected",
                "hint": "source_connect the recorded spec, or switch away and back to restore it",
            }
            for name, raw in self._registry.sources(wid).items()
        ]

    def _state(self, name: str, raw: dict) -> dict | None:
        """`name`'s status against its recorded spec; None when it is free to (re)connect."""
        try:
            wanted = SourceSpec.model_validate(raw)
        except ValueError as e:
            return {"name": name, "status": "failed", "error": str(e)}
        have = self._sources.spec(name)
        live = name in self._sources
        if live and have == wanted:
            return {"name": name, "status": "connected"}
        if live or (have is not None and have != wanted):
            return {
                "name": name,
                "status": "conflict",
                "hint": f"{name!r} is attached with a different configuration; "
                "source_connect the recorded one under another name",
            }
        return None

    async def _restore(self, name: str, raw: dict) -> dict:
        if (state := self._state(name, raw)) is not None:
            return state
        wanted = SourceSpec.model_validate(raw)
        have = self._sources.spec(name)
        try:
            await self._connect(wanted, replace=have is not None, actor="system")
        except Exception as e:  # noqa: BLE001 - a dead source must not block the switch
            _log.info("restoring source %s failed: %r", name, e)
            return {"name": name, "status": "failed", "error": str(e)}
        return {"name": name, "status": "restored"}

    # internals ----------------------------------------------------------
    async def _result(self, info: WorkspaceInfo, previous: str, restore: bool = True) -> dict:
        with self._active.using(info.id):
            threads = self._open_threads()[:OPEN_THREADS_SHOWN]
            # a no-op switch reports the sources as they are: no reconnects, no probes
            sources = (
                await self.restore_sources(info.id) if restore else self.source_states(info.id)
            )
        return {
            "workspace": info.to_dict(),
            "previous": previous,
            "counts": info.counts,
            "open_threads": threads,
            "sources": sources,
        }

    def _notify(self) -> None:
        info = self._registry.get(self._active.active)
        self._active.notify({"kind": "workspace", "active": info.to_dict()})
