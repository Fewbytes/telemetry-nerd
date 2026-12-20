import { seriesName } from "./toUplot";

export type Labels = Record<string, string>;

const MISSING = "—";

/** labels a person wrote to name the thing (Home Assistant, many exporters); best first */
const HUMAN_LABELS = ["friendly_name", "name", "display_name", "title"];
/** identity labels, best first, then unlisted labels alphabetically, then infrastructure labels */
const IDENTITY_LABELS = [...HUMAN_LABELS, "service", "app", "pod", "instance"];
const INFRASTRUCTURE_LABELS = ["job", "host", "domain", "entity", "entity_id"];

const labelRank = (k: string): number => {
  const identity = IDENTITY_LABELS.indexOf(k);
  if (identity >= 0) return identity;
  const infra = INFRASTRUCTURE_LABELS.indexOf(k);
  return infra >= 0 ? IDENTITY_LABELS.length + 1 + infra : IDENTITY_LABELS.length;
};

const humanLabel = (l: Labels): string | undefined => HUMAN_LABELS.map((k) => l[k]).find((v) => v);

/** how many distinct series `keys` tell apart (a missing label counts as its own value) */
const distinguished = (all: Labels[], keys: string[]): number =>
  new Set(all.map((l) => JSON.stringify(keys.map((k) => l[k] ?? null)))).size;

/**
 * short display name for each label set, given ALL label sets drawn together in one panel.
 * A human-readable label (friendly_name, name, ...) wins bare; otherwise the fewest varying
 * labels that tell the series apart, best identity label first, bare when one suffices.
 * The full label set is never dropped: toUplot keeps it as `fullNames` for hover and the table.
 */
export function seriesLabels(all: Labels[]): string[] {
  const keys = [...new Set(all.flatMap((l) => Object.keys(l)))].sort((a, b) => a.localeCompare(b));
  const varying = keys.filter((k) => all.some((l) => l[k] !== all[0][k]));
  const nameVaries = varying.includes("__name__");
  const others = varying.filter((k) => k !== "__name__").sort((a, b) => labelRank(a) - labelRank(b));
  const head = nameVaries ? ["__name__"] : [];
  // greedy: add the label that separates the most series (rank breaks ties) until nothing more is separable
  const chosen: string[] = [];
  const target = distinguished(all, varying);
  while (distinguished(all, [...head, ...chosen]) < target) {
    const best = others.filter((k) => !chosen.includes(k))
      .map((k) => ({ k, n: distinguished(all, [...head, ...chosen, k]) }))
      .reduce((a, b) => (b.n > a.n ? b : a));
    chosen.push(best.k);
  }
  const names = all.map((l) => {
    if (varying.length) {
      const rest = chosen.length === 1 && !nameVaries
        ? (l[chosen[0]] ?? MISSING)
        : chosen.map((k) => `${k}=${l[k] ?? MISSING}`).join(", ");
      const lead = nameVaries ? (l.__name__ ?? MISSING) : "";
      return lead && rest ? `${lead} · ${rest}` : lead || rest;
    }
    const human = humanLabel(l);
    if (human !== undefined) return human;
    if (l.__name__ !== undefined) return l.__name__;
    const rest = keys.filter((k) => l[k] !== undefined);
    // a lone series is what the panel is about; its label set stays on hover
    return all.length === 1 || !rest.length ? "total" : rest.map((k) => `${k}=${l[k]}`).join(", ");
  });
  const seen = new Set(names);
  const dupes = new Map<string, number>();
  const used = new Set<string>();
  return names.map((n) => {
    if (!used.has(n)) { used.add(n); return n; }
    let c = dupes.get(n) ?? 1, cand: string;
    do { cand = `${n} #${++c}`; } while (seen.has(cand) || used.has(cand));
    dupes.set(n, c);
    used.add(cand);
    return cand;
  });
}

/**
 * lookup built once per panel: short name for one series' labels, falling back to seriesName.
 * Identical label sets are one series by design (they share a name), so ` #n` only shows up
 * in `seriesLabels` output, never through this lookup.
 */
export function shortNamer(all: Labels[]): (labels: Labels) => string {
  const byKey = new Map<string, string>();
  const names = seriesLabels(all);
  all.forEach((l, i) => { const k = seriesName(l); if (!byKey.has(k)) byKey.set(k, names[i]); });
  return (labels) => byKey.get(seriesName(labels)) ?? seriesName(labels);
}
