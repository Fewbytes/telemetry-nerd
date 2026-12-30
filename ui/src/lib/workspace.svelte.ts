import {
  ApiError, fetchSnapshot, fetchWorkspaces, openSocket, setViewedWorkspace,
  type AgentNotice, type GlobalFrame, type Presence, type Snapshot, type UiSocket,
  type WorkspaceEvent, type WorkspaceInfo,
} from "./api";
import type { DaemonState } from "./connection";
import { applyHighlightEvent, expire, nextExpiry, type Highlights } from "./highlights";
import { reconcilePanels, withNotice, withWorkspace } from "./workspaces";

const RELOAD_TYPES = new Set([
  "panel.created", "panel.answered", "finding.created", "finding.verdict",
  "annotation.created", "annotation.deleted", "hypothesis.created",
  "hypothesis.status_changed", "gap.created", "thread.message", "panel.closed", "panel.reopened", "panel.y_context", "panel.overlays_set", "panel.unit_refreshed",
  "panel.y_view_suggested", "panel.marginal_set", "panel.view_switched", "code.started", "code.finished",
  "panel_group.created", "panel_group.updated", "panel_group.closed", "panel_group.reopened",
  "workspace.closed", "workspace.reopened",
]);
/** registry changes of a workspace (global frames): the list, and the shown one's title/state */
const REGISTRY = new Set(["workspace.created", "workspace.updated", "workspace.closed", "workspace.reopened", "workspace.deleted"]);

const RETRY_BASE_MS = 1000;
const RETRY_MAX_MS = 15000;

// highlights are transient UI state folded from the stream; they never change the snapshot
export const needsReload = (e: WorkspaceEvent): boolean =>
  !e.type.startsWith("object.") && (e.klass !== "internal" || RELOAD_TYPES.has(e.type));

const bumpsCatalog = (type: string) => /^(catalog|relation|binding)\./.test(type) || type === "proposal.decided";
const bumpsProposals = (type: string) => /^(proposal|lesson)\./.test(type);

export interface WorkspaceOptions {
  /** the shown workspace was deleted (a `gone` frame): the tab moves elsewhere */
  onGone?: (wid: string) => void;
}

/**
 * The board of the workspace this tab shows (design-docs/workspace-scoping.md section 8). The
 * URL names it; `view(wid)` follows the URL: the board clears, the snapshot of `wid` loads, and
 * the socket subscribes to `wid` after the snapshot's seq. Only what is of `wid` applies: a
 * snapshot of another workspace (a slow answer from before a navigation) or a frame of another
 * workspace is dropped. On a reconnect the socket subscribes again after the last seq seen and
 * the snapshot reloads (the daemon may have restarted with other state).
 */
export function createWorkspace(opts: WorkspaceOptions = {}) {
  let snapshot = $state.raw<Snapshot | null>(null);
  let error = $state.raw<string | null>(null);
  let daemon = $state<DaemonState>("connecting");
  let presence = $state.raw<Presence | null>(null);
  let highlights = $state.raw<Highlights>(new Map());
  let catalogSeq = $state(0); // bumps when anything the metric card shows may have changed
  let proposalsSeq = $state(0); // bumps when a retrospective proposal or lesson changes
  let notices = $state.raw<AgentNotice[]>([]);
  let viewed = $state<string | null>(null);
  let expiryTimer: ReturnType<typeof setTimeout> | undefined;
  let workspaces = $state.raw<WorkspaceInfo[]>([]);
  // the newest seq of `viewed`'s log this tab has (snapshot or event): what a (re)subscribe
  // replays after
  let lastSeq = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let retryTimer: ReturnType<typeof setTimeout> | undefined;
  let failures = 0;
  let socket: UiSocket | null = null;
  let subscribed: string | null = null;

  // Requests overlap (the popover opening, a switch, a rename's frame) and may be answered out of
  // order: only the latest one applies, or a slow earlier response would revert a rename.
  let listReq = 0;
  const refreshList = () => {
    const n = ++listReq;
    return fetchWorkspaces().then((l) => { if (n === listReq) workspaces = l.workspaces; }).catch(() => { /* the list is a convenience; the next switch refetches */ });
  };
  // A create/rename/close this UI saw saved shows at once, not after its frame and a refetch (a
  // loaded daemon answers those late). The refetch issued here voids every earlier request: one
  // sent before the save may be answered from before it and would revert it.
  const applyWorkspace = (info: WorkspaceInfo) => {
    workspaces = withWorkspace(workspaces, info);
    if (snapshot !== null && snapshot.workspace.id === info.id) {
      const w = snapshot.workspace;
      if (info.title !== w.title || info.question !== w.question || info.closed !== w.closed) {
        snapshot = { ...snapshot, workspace: { ...w, title: info.title, question: info.question, closed: info.closed } };
      }
    }
    void refreshList();
  };

  const clearHighlights = () => {
    highlights = new Map();
    armExpiry();
  };

  const load = (): Promise<void> => {
    const wid = viewed;
    if (wid === null) return Promise.resolve();
    return fetchSnapshot(wid)
      .then((s) => {
        // a snapshot of a workspace no longer shown (the tab navigated while it was in flight),
        // or older than what is applied (loads overlap and may be answered out of order)
        if (wid !== viewed || s.workspace_id !== wid || s.workspace.id !== wid) return;
        if (snapshot !== null && s.seq < snapshot.seq) return;
        // keep unchanged panels' object identity across the reload (bead rhe2): otherwise every
        // panel component's data-fetch effect, keyed off its `panel` prop's identity, reruns.
        const panels = snapshot !== null && s.panels ? reconcilePanels(snapshot.panels ?? [], s.panels) : s.panels;
        snapshot = panels === s.panels ? s : { ...s, panels };
        lastSeq = Math.max(lastSeq, s.seq);
        error = null;
        failures = 0;
        if (subscribed !== wid && socket !== null) {
          subscribed = wid;
          socket.subscribe(wid, () => lastSeq);
        }
      })
      .catch((e) => {
        if (wid !== viewed) return;
        error = String(e);
        if (e instanceof ApiError && e.status === 404) {
          opts.onGone?.(wid); // no such workspace (deleted, or a stale link)
          return;
        }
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

  /** Show workspace `wid` (the URL changed): a new board, nothing of the old one carried over. */
  const view = (wid: string) => {
    if (wid === viewed) return;
    viewed = wid;
    setViewedWorkspace(wid);
    snapshot = null;
    error = null;
    lastSeq = 0;
    failures = 0;
    clearTimeout(timer);
    clearTimeout(retryTimer);
    clearHighlights();
    // the delivery state shown is the subscribed workspace's: unknown until its presence frame
    if (presence !== null) {
      presence = { ...presence, delivered_up_to: 0, undelivered: [], bound: [], workspace_id: null };
    }
    notices = notices.filter((n) => n.workspace_id !== wid);
    void load();
    void refreshList();
  };

  const onEvent = (e: WorkspaceEvent) => {
    if (e.workspace_id !== viewed || subscribed !== viewed) return; // another workspace's: never applied
    lastSeq = Math.max(lastSeq, e.seq);
    if (bumpsCatalog(e.type)) catalogSeq++;
    if (bumpsProposals(e.type)) proposalsSeq++;
    const next = applyHighlightEvent(highlights, e, Date.now());
    if (next !== highlights) {
      highlights = next;
      armExpiry();
    }
    if (needsReload(e)) schedule();
  };

  const onGlobal = (f: GlobalFrame) => {
    if (f.type === "agent.notice") {
      const n = f as AgentNotice;
      if (n.workspace_id !== viewed) notices = withNotice(notices, n);
      return;
    }
    if (bumpsCatalog(f.type)) catalogSeq++;
    if (bumpsProposals(f.type)) proposalsSeq++;
    const of = f.workspace_id ?? (f.type === "workspace.deleted" ? (f.object_id ?? null) : null);
    if (REGISTRY.has(f.type)) {
      void refreshList();
      if (of !== null && of === viewed && f.type !== "workspace.deleted") schedule();
      if (f.type === "workspace.deleted" && of !== null) notices = notices.filter((n) => n.workspace_id !== of);
    }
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
    /** open workspaces, as last fetched or saved from this UI */
    get workspaces() { return workspaces; },
    /** the workspace the tab shows (the URL's) */
    get viewed() { return viewed; },
    /** the agent's activity in other workspaces, newest first (one per workspace) */
    get notices() { return notices; },
    dismissNotice(wid: string) { notices = notices.filter((n) => n.workspace_id !== wid); },
    refreshWorkspaces: refreshList,
    /** a workspace this UI created, renamed, closed or reopened, as the daemon saved it */
    applyWorkspace,
    reload: load,
    view,
    start(): () => void {
      let dropped = false;
      socket = openSocket({
        onEvent,
        onGlobal,
        onPresence: (p) => {
          // of the subscribed workspace, or of none (before a subscribe): never another's
          if (p.workspace_id == null || p.workspace_id === viewed) presence = p;
        },
        onSubscription: (f) => {
          if (f.workspace_id !== viewed) return;
          if (f.type === "gone") {
            subscribed = null;
            snapshot = null;
            error = `workspace ${f.workspace_id} was deleted`;
            opts.onGone?.(f.workspace_id);
          } else if (f.type === "reset") {
            // the log is behind what this tab saw: the daemon has other state; start over
            lastSeq = f.head ?? 0;
            snapshot = null;
            schedule();
          }
        },
        onOpen: () => {
          daemon = "connected";
          // resync after an outage: the daemon may have restarted with other state (the
          // socket subscribes again after lastSeq on its own)
          if (dropped) {
            schedule();
            void refreshList();
          }
        },
        onClose: () => {
          dropped = true;
          daemon = "reconnecting";
          presence = null;
        },
      });
      if (viewed !== null && subscribed === null) void load();
      return () => {
        clearTimeout(timer); clearTimeout(retryTimer); clearTimeout(expiryTimer);
        socket?.stop();
        socket = null;
        subscribed = null;
      };
    },
  };
}
