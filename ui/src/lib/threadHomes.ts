import type { Annotation, Snapshot, Thread } from "./api";
import { citedHypothesisIds } from "./findings";

/**
 * Where anchored threads render (mtkf). ask(anchor=...) takes any p/a/h/f/g/c id; each thread
 * renders next to its object when that object has a card or row, so the user can read and
 * reply in place and the t-chip's flash (domId `thread-<id>`) finds it:
 *  - an open panel, or an annotation drawn on one: under the panel (Panel.svelte)
 *  - a hypothesis with a card (not an uncited hidden one, which has no card by default),
 *    a finding, a gap: under its card
 *  - a code run: under its row in "Code runs" (nerd mode only)
 *  - an annotation on a closed panel: under its row in "Annotations on closed panels" (nerd only)
 * Everything else (a closed panel, an uncited hidden hypothesis, a workspace-wide or deleted
 * annotation, an object the UI does not know) is listed in the sidebar chat, headed "about <id>".
 * Every anchored thread renders exactly once, so the thread's DOM id is unique.
 */
export interface ThreadPlacement {
  /** anchor id -> its threads, for card/row homes in the sidebar (not panels: Panel.svelte
   * selects its own with `panelThreads`) */
  byAnchor: Map<string, Thread[]>;
  /** anchored threads whose object has no rendered home: shown in the sidebar chat */
  homeless: Thread[];
}

/** Threads rendered under an open panel: anchored on it, or on an annotation drawn only on it
 * (a workspace-wide annotation, `panel: null`, draws on every panel, so its threads go to the
 * sidebar chat instead of rendering once per panel). */
export function panelThreads(threads: Thread[], panelId: string, annotations: Annotation[]): Thread[] {
  const anns = new Set(annotations.filter((a) => !a.deleted && a.panel === panelId).map((a) => a.id));
  return threads.filter((t) => t.anchor !== null && (t.anchor === panelId || anns.has(t.anchor)));
}

/** Split the snapshot's anchored threads into those with a sidebar card/row home and the
 * homeless rest. `simple` mode renders no code runs and no closed-panel annotations. */
export function placeThreads(snap: Snapshot, simple: boolean): ThreadPlacement {
  const openPanels = new Set(snap.panels.filter((p) => !p.closed).map((p) => p.id));
  const cited = citedHypothesisIds(snap.findings);
  const cards = new Set<string>([
    ...snap.hypotheses.filter((h) => !h.hidden || cited.has(h.id)).map((h) => h.id),
    ...snap.findings.map((f) => f.id),
    ...snap.gaps.map((g) => g.id),
    ...(simple ? [] : (snap.code ?? []).map((c) => c.id)),
  ]);
  const onPanel = new Set<string>(openPanels);
  for (const a of snap.annotations) {
    if (a.deleted || a.panel === null) continue;
    if (openPanels.has(a.panel)) onPanel.add(a.id);
    else if (!simple) cards.add(a.id);
  }
  const byAnchor = new Map<string, Thread[]>();
  const homeless: Thread[] = [];
  for (const t of snap.threads) {
    if (t.anchor === null || onPanel.has(t.anchor)) continue;
    if (cards.has(t.anchor)) byAnchor.set(t.anchor, [...(byAnchor.get(t.anchor) ?? []), t]);
    else homeless.push(t);
  }
  return { byAnchor, homeless };
}
