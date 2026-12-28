import type { AgentNotice, Panel, WorkspaceInfo } from "./api";

const panelEqual = (a: Panel, b: Panel): boolean =>
  a === b || (
    a.question === b.question && a.status === b.status && a.answered_by === b.answered_by &&
    a.closed === b.closed && a.created_at_ms === b.created_at_ms &&
    JSON.stringify(a.spec) === JSON.stringify(b.spec) &&
    JSON.stringify(a.datasets) === JSON.stringify(b.datasets)
  );

/**
 * `next`, with any panel that is byte-for-byte unchanged from `prev` (same id, same spec/dataset
 * and every other field) replaced by `prev`'s own object. A reload re-parses the whole snapshot
 * from JSON, so every panel gets a fresh reference even when nothing about it moved; panel
 * components key their data fetch off their `panel` prop's identity (bead rhe2), so a reload
 * otherwise refetches all of them. Reusing the old reference for untouched panels leaves their
 * components' props unchanged and so skips that refetch; a panel whose spec, dataset or any
 * other field changed gets `next`'s own (new) object, so its component still refetches as normal.
 * Does not mutate either array.
 */
export const reconcilePanels = (prev: Panel[], next: Panel[]): Panel[] => {
  if (prev.length === 0) return next;
  const byId = new Map(prev.map((p) => [p.id, p]));
  let anyReused = false;
  const out = next.map((p) => {
    const old = byId.get(p.id);
    if (old && old !== p && panelEqual(old, p)) { anyReused = true; return old; }
    return p;
  });
  return anyReused ? out : next;
};

/** The id of the one Charts workspace, or null before the first ad-hoc chart created it. */
export const chartsWorkspaceId = (list: WorkspaceInfo[]): string | null =>
  list.find((w) => w.kind === "charts")?.id ?? null;

/** The investigation a tab without a workspace in its URL opens: the most recently used open
 * one (the list is newest first), else null. */
export const defaultWorkspaceId = (list: WorkspaceInfo[]): string | null =>
  list.find((w) => w.kind === "investigation" && !w.closed)?.id ?? null;

/** At most this many notices show; one per workspace (its newest). */
export const MAX_NOTICES = 3;

/** `list` with notice `n` first, replacing an older one of its workspace. Does not mutate `list`. */
export const withNotice = (list: AgentNotice[], n: AgentNotice): AgentNotice[] =>
  [n, ...list.filter((x) => x.workspace_id !== n.workspace_id)].slice(0, MAX_NOTICES);

/** "Claude opened a panel in “p99 latency”: Why did p99 rise?" */
export const noticeText = (n: AgentNotice): string => {
  const what: Record<string, string> = {
    "panel.created": "opened a panel", "panel_group.created": "opened a panel group",
    "thread.message": "answered", "finding.created": "recorded a finding",
    "workspace.created": "started an investigation",
  };
  const did = what[n.event] ?? n.event;
  return `Claude ${did} in “${n.title}”${n.summary ? `: ${n.summary}` : ""}`;
};

const pad = (n: number) => String(n).padStart(2, "0");

/** "Investigation 2026-10-03 14:05" in local time. */
export const defaultTitle = (now: Date): string =>
  `Investigation ${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())} ` +
  `${pad(now.getHours())}:${pad(now.getMinutes())}`;

/** The tab's viewed workspace first, then the rest by most recent activity. Does not mutate `list`. */
export const sortForSwitcher = (list: WorkspaceInfo[], viewedId: string): WorkspaceInfo[] =>
  [...list].sort(
    (a, b) => Number(b.id === viewedId) - Number(a.id === viewedId) || b.last_activity_ms - a.last_activity_ms,
  );

/** `list` with a saved `info` in it: replaced in place or appended; a closed one leaves a list of
 * open ones (`closed` false) and stays in a full one. Does not mutate `list`. */
export const withWorkspace = (list: WorkspaceInfo[], info: WorkspaceInfo, closed = false): WorkspaceInfo[] => {
  if (info.closed && !closed) return list.filter((w) => w.id !== info.id);
  return list.some((w) => w.id === info.id) ? list.map((w) => (w.id === info.id ? info : w)) : [...list, info];
};

/** `list` without workspace `id` (deleted). Does not mutate `list`. */
export const withoutWorkspace = (list: WorkspaceInfo[], id: string): WorkspaceInfo[] =>
  list.some((w) => w.id === id) ? list.filter((w) => w.id !== id) : list;
