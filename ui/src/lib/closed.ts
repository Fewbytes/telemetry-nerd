// The "Closed" list: panels and groups the user closed (kept, never deleted) that can be reopened.
import type { Snapshot } from "./api";
import { KIND_LABELS } from "./groups";

export interface ClosedEntry { kind: "panel" | "group"; id: string; label: string }

const short = (s: string, n = 60) => (s.length > n ? `${s.slice(0, n - 1)}…` : s);

/** Closed groups first, then closed panels that are not members of a closed group (those come back with it). */
export function closedEntries(snap: Pick<Snapshot, "closed_panels" | "closed_groups"> | null | undefined): ClosedEntry[] {
  const groups = snap?.closed_groups ?? [];
  const inGroup = new Set(groups.flatMap((g) => g.panels));
  return [
    ...groups.map((g): ClosedEntry => ({
      kind: "group", id: g.id,
      label: `${KIND_LABELS[g.kind] ?? g.kind} ${g.key} (${g.panels.length} panel${g.panels.length === 1 ? "" : "s"})`,
    })),
    ...(snap?.closed_panels ?? []).filter((p) => !inGroup.has(p.id)).map((p): ClosedEntry => ({ kind: "panel", id: p.id, label: short(p.question) })),
  ];
}
