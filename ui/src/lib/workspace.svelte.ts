import {
  fetchWorkspace, fetchWorkspaces, subscribe,
  type Presence, type Snapshot, type WorkspaceEvent, type WorkspaceInfo,
} from "./api";
import type { DaemonState } from "./connection";
import { applyHighlightEvent, expire, nextExpiry, type Highlights } from "./highlights";
import { reconcilePanels, withWorkspace, workspaceChanged } from "./workspaces";

const RELOAD_TYPES = new Set([
  "panel.created", "panel.answered", "finding.created", "finding.verdict",
  "annotation.created", "annotation.deleted", "hypothesis.created",
  "hypothesis.status_changed", "gap.created", "thread.message", "panel.closed", "panel.reopened", "panel.y_context", "panel.overlays_set", "panel.unit_refreshed",
  "panel.y_view_suggested", "panel.marginal_set", "panel.view_switched", "code.started", "code.finished",
  "panel_group.created", "panel_group.updated", "panel_group.closed", "panel_group.reopened",
  "workspace.closed", "workspace.reopened",
]);

const RETRY_BASE_MS = 1000;
const RETRY_MAX_MS = 15000;

// highlights are transient UI state folded from the stream; they never change the snapshot
export const needsReload = (e: WorkspaceEvent): boolean =>
  !e.type.startsWith("object.") && (e.klass !== "internal" || RELOAD_TYPES.has(e.type));

export function createWorkspace() {
  let snapshot = $state.raw<Snapshot | null>(null);
  let error = $state.raw<string | null>(null);
  let daemon = $state<DaemonState>("connecting");
  let presence = $state.raw<Presence | null>(null);
  let highlights = $state.raw<Highlights>(new Map());
  let catalogSeq = $state(0); // bumps when anything the metric card shows may have changed
  let proposalsSeq = $state(0); // bumps when a retrospective proposal or lesson changes
  let expiryTimer: ReturnType<typeof setTimeout> | undefined;
  let workspaces = $state.raw<WorkspaceInfo[]>([]);
  // Seqs are per workspace (design workspace-scoping, phase 2): lastSeq counts `seqOf`'s log
  // and restarts when the stream or a snapshot moves to another workspace.
  let lastSeq = 0;
  let seqOf: string | null = null;
  const restartSeq = (wid: string) => {
    if (wid !== seqOf) {
      seqOf = wid;
      lastSeq = 0;
    }
  };
  // the workspace the latest frame named; null until one arrives and after the socket drops
  // (frames are not replayed, so after an outage only the snapshot knows what is active)
  let target: string | null = null;
  let frames = 0; // workspace frames seen; a load started before the latest one is outdated
  let loads = 0; // loads issued; an answer to one issued before the applied one is outdated
  let applied = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let retryTimer: ReturnType<typeof setTimeout> | undefined;
  let failures = 0;

  // Requests overlap (the popover opening, a switch, a rename's frame) and may be answered out of
  // order: only the latest one applies, or a slow earlier response would revert a rename.
  let listReq = 0;
  const refreshList = () => {
    const n = ++listReq;
    return fetchWorkspaces().then((l) => { if (n === listReq) workspaces = l.workspaces; }).catch(() => { /* the list is a convenience; the next switch refetches */ });
  };
  // A create/rename/archive/open this UI saw saved shows at once, not after its frame and a refetch
  // (a loaded daemon answers those late). The refetch issued here voids every earlier request:
  // one sent before the save may be answered from before it and would revert it.
  const applyWorkspace = (info: WorkspaceInfo) => {
    workspaces = withWorkspace(workspaces, info);
    void refreshList();
  };

  // a switch invalidates everything the board shows: highlights belong to the old workspace
  const clearHighlights = () => {
    highlights = new Map();
    armExpiry();
  };

  const load = (): Promise<void> => {
    const startSeq = seqOf;
    const startAt = lastSeq;
    const startFrames = frames;
    const n = ++loads;
    return fetchWorkspace()
      .then((s) => {
        const id = s.workspace.id;
        const shown = snapshot?.workspace.id;
        // Never apply a stale snapshot: concurrent loads can return out of order. One issued
        // before the applied one is outdated; of the shown workspace, last_seq orders them
        // (seqs are per workspace: another workspace's tell nothing).
        const newer = n > applied && (id !== shown
          || (s.last_seq >= (startSeq === id ? startAt : 0) && s.last_seq >= (snapshot?.last_seq ?? 0)));
        let fresh: boolean;
        if (target === null) {
          // No frame to go by (the first load, or the resync after an outage). A snapshot of
          // the shown workspace must not be behind the stream.
          fresh = newer && (id !== shown || s.last_seq >= (seqOf === id ? lastSeq : 0));
        } else if (id === target) {
          // The /ws stream forwards a switch's frame and then the new workspace's events before
          // this fetch lands, so the first snapshot of the frame's workspace wins even when
          // those events raised lastSeq past it.
          fresh = n > applied && (s.last_seq >= (seqOf === id ? lastSeq : 0) || shown !== target);
        } else {
          // A load that raced a later frame (a switch and a switch back) is for a workspace no
          // longer active: dropped. With no frame since the fetch started, the daemon switched
          // and its frame was lost (a full queue) or is still in flight: the snapshot wins.
          fresh = startFrames === frames && newer;
          if (fresh) target = id;
        }
        if (fresh) {
          const first = snapshot === null;
          const switched = workspaceChanged(snapshot, s);
          // keep unchanged panels' object identity across the reload (bead rhe2): otherwise every
          // panel component's data-fetch effect, keyed off its `panel` prop's identity, reruns.
          const panels = !switched && snapshot !== null && s.panels
            ? reconcilePanels(snapshot.panels ?? [], s.panels)
            : s.panels;
          snapshot = panels === s.panels ? s : { ...s, panels };
          applied = n;
          restartSeq(id);
          error = null;
          if (switched) clearHighlights();
          if (switched || first) refreshList();
        }
        if (seqOf === id) lastSeq = Math.max(lastSeq, s.last_seq);
        failures = 0;
      })
      .catch((e) => {
        error = String(e);
        // the daemon may be restarting: keep retrying with backoff until a snapshot lands
        clearTimeout(retryTimer);
        retryTimer = setTimeout(load, Math.min(RETRY_MAX_MS, RETRY_BASE_MS * 2 ** failures++));
      });
  };

  const armExpiry = () => {
    clearTimeout(expiryTimer);
    const at = nextExpiry(highlights);
    if (at === null) return;
    expiryTimer = setTimeout(() => {
      highlights = expire(highlights, Date.now());
      armExpiry();
    }, Math.max(0, at - Date.now()));
  };

  const schedule = () => {
    clearTimeout(timer);
    timer = setTimeout(load, 100);
  };

  return {
    get snapshot() { return snapshot; },
    get error() { return error; },
    /** UI socket to the daemon */
    get daemon() { return daemon; },
    /** latest presence frame; null until known and while the daemon is unreachable */
    get presence() { return presence; },
    /** a counter that changes whenever catalog claims, relations or bindings change */
    get catalogSeq() { return catalogSeq; },
    /** a counter that changes whenever a catalog proposal or a lesson changes */
    get proposalsSeq() { return proposalsSeq; },
    /** active highlights (Claude's and the user's), expired ones already dropped */
    get highlights() { return highlights; },
    /** non-archived workspaces, as last fetched or saved from this UI */
    get workspaces() { return workspaces; },
    refreshWorkspaces: refreshList,
    /** a workspace this UI created, renamed, archived or opened, as the daemon saved it */
    applyWorkspace,
    reload: load,
    start(): () => void {
      let stopUnsub = () => {};
      let stopped = false;
      load().then(() => {
        if (stopped) return;
        let dropped = false;
        stopUnsub = subscribe((e) => {
          // live events are the shown workspace's: one of another means the daemon's view
          // moved without a frame (a full queue dropped it): reload
          if (e.workspace_id !== seqOf) {
            restartSeq(e.workspace_id);
            if (e.workspace_id !== snapshot?.workspace.id) schedule();
          }
          lastSeq = Math.max(lastSeq, e.seq);
          if (/^(catalog|relation|binding)\./.test(e.type) || e.type === "proposal.decided") catalogSeq++;
          if (/^(proposal|lesson)\./.test(e.type)) proposalsSeq++;
          const next = applyHighlightEvent(highlights, e, Date.now());
          if (next !== highlights) {
            highlights = next;
            armExpiry();
          }
          if (needsReload(e)) schedule();
        }, () => lastSeq, () => seqOf, {
          onPresence: (p) => (presence = p),
          onView: (v) => { location.hash = v.hash; },
          // a rename/archive changes only the list and the shown title; the board is untouched.
          // On a switch, the reloaded snapshot refreshes the list once it lands.
          onWorkspace: (f) => {
            target = f.active.id;
            frames++;
            restartSeq(f.active.id);
            if (snapshot !== null && f.active.id === snapshot.workspace.id) {
              // only when something shown changed: a new snapshot re-renders, and so refetches,
              // every panel, and another workspace's rename or archive changes nothing here
              const w = snapshot.workspace;
              if (f.active.title !== w.title || f.active.question !== w.question || f.active.archived !== w.archived) {
                snapshot = { ...snapshot, workspace: f.active };
              }
              refreshList();
            } else {
              clearHighlights();
              load();
            }
          },
          onOpen: () => {
            daemon = "connected";
            // resync after an outage: the daemon may have restarted with other state
            if (dropped) schedule();
          },
          onClose: () => {
            dropped = true;
            target = null;
            daemon = "reconnecting";
            presence = null;
          },
        });
      });
      return () => { stopped = true; clearTimeout(timer); clearTimeout(retryTimer); clearTimeout(expiryTimer); stopUnsub(); };
    },
  };
}
