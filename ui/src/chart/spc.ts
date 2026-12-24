import type uPlot from "uplot";
import { fmtRange, fmtTimeDated } from "../lib/format";
import { sourceCounts, sourceText, type VariationSource } from "../lib/sources";

/** SPC panel (bead lkn.1): series, centre line, 3-sigma band from a stated baseline, violations. */
/** `source` (spec §5.4): special cause, a common-cause false alarm, or undetermined. */
export interface SpcViolation { ts: number; value: number; rules: string[]; source?: VariationSource }
/**
 * Count chart (i9wz): an event-count series whose baseline is all or mostly zero has no 3σ band
 * (MAD σ = 0); its events per step are drawn against the baseline rate and an exact upper limit
 * per judged step under each of the departure test's two models (null off the judged steps).
 */
export interface SpcCounts {
  events: (number | null)[]; expected: (number | null)[];
  upper_poisson: (number | null)[]; upper_clustered: (number | null)[];
  units: string; alpha_step: number; alpha: number; dispersion: number; dispersion_source: string;
  baseline_events: number; n_baseline: number; n_judged: number; events_judged: number;
  p: number; p_clustered: number | null; source: VariationSource; summary: string; method: string;
  /** insufficient_data: the clustered model did not apply (principle 19): no clustered limit */
  status?: string;
  /** 1qnq: a counter born in the range, absent from its history while its sibling reported:
   * are its events new since the history window? (the onset is not dated within the range) */
  new_events?: { status: string; source: VariationSource; first_event_ms: number; history_steps: number; p_clustered: number | null };
}
export interface SpcSeries {
  id: string; labels: Record<string, string>; ts: number[]; value: (number | null)[];
  verdict: string; also: string[]; n: number;
  mode: "individuals" | "ar1_residuals" | "insufficient_data" | "counts"; reason?: string;
  counts?: SpcCounts;
  centre?: (number | null)[]; sigma?: number; n_baseline?: number; n_eff_baseline?: number;
  in_control?: boolean | null; violations?: SpcViolation[];
  /** limit uncertainty (99%, from the baseline's n_eff): the level's interval and sigma's */
  level?: number | null; centre_interval?: (number | null)[]; sigma_interval?: (number | null)[];
  /** seasonal part of the centre: none | harmonics | profile | harmonics+profile */
  seasonal?: string;
  seasonal_profile?: { profile: string; expr: string; model: string; history: string; judged_hours_excluded: number };
  /** 09qv.7: the deciding detectors' model of the marginal; baseline_ranks when the baseline is
   * heavy-tailed, skewed or coarse (distribution-free: beyond the baseline's range, EWMA / CUSUM on ranks) */
  marginal?: "normal" | "baseline_ranks";
}
/** kind "reference": a separately fetched earlier window (not in the plotted range). */
export interface SpcBaseline { start_ms: number; end_ms: number; basis: string; kind?: "window" | "reference" }

/** Rules whose points are (near) independent and decide in/out of control. */
export const DECIDING = new Set(["outside_limits", "beyond_3sigma", "ewma", "cusum", "above_clustered_limit", "beyond_baseline_range"]);
/** 09qv.7: on a baseline_ranks chart beyond 3σ is a supplementary rule (its normal rate does not apply). */
const DECIDING_RANKS = new Set([...DECIDING].filter((r) => r !== "beyond_3sigma"));
/** The rules that decide on this series' chart. */
export const decidingRules = (s: SpcSeries): Set<string> => (s.marginal === "baseline_ranks" ? DECIDING_RANKS : DECIDING);
const RULE_TEXT: Record<string, string> = {
  outside_limits: "outside the 3σ band",
  beyond_3sigma: "beyond 3σ",
  "2_of_3_beyond_2sigma": "2 of 3 beyond 2σ",
  "4_of_5_beyond_1sigma": "4 of 5 beyond 1σ",
  "8_in_a_row_one_side": "8 in a row on one side",
  ewma: "EWMA",
  cusum: "CUSUM",
  above_clustered_limit: "above the clustered-model limit",
  above_poisson_limit: "above the Poisson limit only",
  beyond_baseline_range: "beyond the baseline's range",
};
const ruleText = (r: string) => RULE_TEXT[r] ?? r;
/** What each rule means, for the hover over a flagged point. */
const RULE_DETAIL: Record<string, string> = {
  outside_limits: "outside centre ± 3σ (marginal σ from the baseline)",
  beyond_3sigma: "beyond 3σ of the standardised sequence (deciding)",
  "2_of_3_beyond_2sigma": "2 of the last 3 points beyond 2σ on one side (supplementary)",
  "4_of_5_beyond_1sigma": "4 of the last 5 points beyond 1σ on one side (supplementary)",
  "8_in_a_row_one_side": "8 points in a row on one side of the centre (supplementary)",
  ewma: "EWMA (λ 0.2, L 3) crossed its limit: a small sustained shift (deciding)",
  cusum: "CUSUM (k 0.5, h 5) crossed its limit: a sustained shift (deciding)",
  above_clustered_limit: "more events than the step's exact upper limit allowing clustered events (the cautious model; deciding)",
  above_poisson_limit: "more events than the step's exact Poisson upper limit (independent events), within the clustered-model limit: undetermined",
  beyond_baseline_range: "above the baseline's maximum or below its minimum (distribution-free: the baseline's marginal is not near normal; deciding)",
};
const ruleDetail = (r: string) => RULE_DETAIL[r] ?? r;

/** Intervals of the level and sigma, as offsets from the centre curve; null when absent. */
export function limitIntervals(s: SpcSeries): { dlo: number; dhi: number; slo: number; shi: number } | null {
  const [clo, chi] = s.centre_interval ?? [], [slo, shi] = s.sigma_interval ?? [];
  if (s.level == null || clo == null || chi == null || slo == null || shi == null) return null;
  return { dlo: clo - s.level, dhi: chi - s.level, slo, shi };
}

/**
 * Columns: x (s), value, centre, lower 3σ, upper 3σ, then the limits' 99% intervals (upper
 * limit lo/hi, lower limit lo/hi, centre lo/hi: the level's and σ's intervals combined, so
 * each limit inherits both). A null row at each gap: lines break, never interpolate.
 */
export function toSpcUplot(s: SpcSeries, stepMs: number): { data: uPlot.AlignedData; bands: uPlot.Band[] } {
  const cols: (number | null)[][] = Array.from({ length: 10 }, () => []);
  const x: number[] = [];
  const sig = s.sigma ?? null;
  const iv = limitIntervals(s);
  s.ts.forEach((t, i) => {
    if (i > 0 && t - s.ts[i - 1] > stepMs) {
      x.push((s.ts[i - 1] + stepMs) / 1000);
      cols.forEach((c) => c.push(null));
    }
    const ci = s.centre?.[i] ?? null;
    const ok = ci !== null && sig !== null;
    x.push(t / 1000);
    const row = [
      s.value[i], ci, ok ? ci - 3 * sig : null, ok ? ci + 3 * sig : null,
      ok && iv ? ci + iv.dlo + 3 * iv.slo : null, ok && iv ? ci + iv.dhi + 3 * iv.shi : null,
      ok && iv ? ci + iv.dlo - 3 * iv.shi : null, ok && iv ? ci + iv.dhi - 3 * iv.slo : null,
      ok && iv ? ci + iv.dlo : null, ok && iv ? ci + iv.dhi : null,
    ];
    row.forEach((v, k) => cols[k].push(v));
  });
  const bands: uPlot.Band[] = [{ series: [4, 3] }];
  if (iv) bands.push({ series: [6, 5] }, { series: [8, 7] }, { series: [10, 9] });
  return { data: [x, ...cols] as uPlot.AlignedData, bands };
}

/**
 * Count chart columns: x (s), events per step, baseline rate, clustered upper limit, Poisson
 * upper limit (limits null off the judged steps). A null row at each gap, as toSpcUplot.
 */
export function toCountUplot(s: SpcSeries, stepMs: number): { data: uPlot.AlignedData } {
  const c = s.counts;
  const cols: (number | null)[][] = Array.from({ length: 4 }, () => []);
  const x: number[] = [];
  s.ts.forEach((t, i) => {
    if (i > 0 && t - s.ts[i - 1] > stepMs) {
      x.push((s.ts[i - 1] + stepMs) / 1000);
      cols.forEach((col) => col.push(null));
    }
    x.push(t / 1000);
    const row = [c?.events[i] ?? null, c?.expected[i] ?? null, c?.upper_clustered[i] ?? null, c?.upper_poisson[i] ?? null];
    row.forEach((v, k) => cols[k].push(v));
  });
  return { data: [x, ...cols] as uPlot.AlignedData };
}

const p2 = (p: number) => (p < 1e-3 ? p.toExponential(1) : String(Number(p.toPrecision(2))));

/** 1qnq: the new-events claim, when it holds: new since the history window, onset not dated. */
function newEventsText(c: SpcCounts): string {
  const n = c.new_events;
  if (!n || n.status !== "special_cause" || n.p_clustered == null) return "";
  return ` · new events: none in the ${n.history_steps} history steps (the series absent, its live sibling reporting), clustered p ${p2(n.p_clustered)}; `
    + `they began after the history window, at or before ${fmtTimeDated(n.first_event_ms)} UTC (the first event; the onset is not dated within the range)`;
}

/** The count chart's caption: what is drawn, each limit's model, the departure's two p values. */
export function countLegend(s: SpcSeries, b: SpcBaseline, poissonOnly = true): string {
  const c = s.counts;
  if (!c) return spcLegend(s, b);
  const reference = b.kind === "reference";
  const base = reference
    ? `the baseline ${b.basis}, ${fmtRange(b.start_ms, b.end_ms)} UTC, not drawn (every step shown is judged)`
    : b.basis === "stated" ? "the shaded stated baseline" : "the shaded baseline (first half, default)";
  const why = s.reason ? `No 3σ band (${s.reason}): ` : "No 3σ band: ";
  const d = Number(c.dispersion.toPrecision(3));
  const counts = sourceCounts(s.violations ?? []);
  const marks = poissonOnly ? "hollow: above the Poisson limit only (undetermined)" : "Poisson-only marks hidden";
  const head = `${why}${c.units} against ${base}'s rate (${c.baseline_events} events in ${c.n_baseline} steps, dashed) · `
    + `upper limit per judged step, exact conditional test of the step against the baseline at ${p2(c.alpha_step)} per step `
    + `(${c.alpha * 100}% over the ${c.n_judged} judged steps, Bonferroni): `;
  if (c.status === "insufficient_data" || c.p_clustered == null) {
    return head + `dotted Poisson (independent events); no clustered limit: the clustered model does not apply here (insufficient data: too short a baseline or a history at another rate) · `
      + `${marks}${counts ? ` · signals: ${counts}` : ""} · `
      + `departure over all judged steps: ${c.events_judged} events, Poisson p ${p2(c.p)} → not decided (insufficient data)`
      + newEventsText(c) + `; hover a point for why it is flagged`;
  }
  return head + `solid allowing clustered events (D ${d}, from ${c.dispersion_source.replace("_", " ")}; the cautious model), `
    + `dotted Poisson (independent events) · filled: above the clustered limit (special cause), ${marks}${counts ? ` · signals: ${counts}` : ""} · `
    + `departure over all judged steps: ${c.events_judged} events, Poisson p ${p2(c.p)}, clustered p ${p2(c.p_clustered)} → ${sourceText(c.source)}; hover a point for why it is flagged`;
}

/** Baseline window in seconds, clipped to the plotted range (null if outside it). */
export function baselineSpan(b: SpcBaseline, xmin: number, xmax: number): [number, number] | null {
  const a = Math.max(b.start_ms / 1000, xmin), z = Math.min(b.end_ms / 1000, xmax);
  return z > a ? [a, z] : null;
}

export interface SpcMark { x: number; y: number; deciding: boolean; text: string; rules: string[]; source?: VariationSource }

/** Flagged points; `supplementary: false` keeps only those a deciding rule flagged. */
export function violationMarks(s: SpcSeries, supplementary = true): SpcMark[] {
  const deciding = decidingRules(s);
  return (s.violations ?? [])
    .map((p) => ({
      x: p.ts / 1000, y: p.value, deciding: p.rules.some((r) => deciding.has(r)),
      text: p.rules.map(ruleText).join(", "), rules: p.rules, source: p.source,
    }))
    .filter((m) => supplementary || m.deciding);
}

/** The mark nearest to the pointer within `radius` px (positions in the same px space). */
export function nearestMark<M extends { x: number; y: number }>(
  marks: M[], px: number, py: number, toPx: (m: M) => [number, number], radius = 6,
): M | null {
  let best: M | null = null, bd = radius * radius;
  for (const m of marks) {
    const [mx, my] = toPx(m);
    const d = (mx - px) ** 2 + (my - py) ** 2;
    if (d <= bd) { bd = d; best = m; }
  }
  return best;
}

/** Hover text for a flagged point: when, value, and every rule it broke with what it means. */
export function markTip(m: SpcMark, stepMs: number): string {
  const t = m.x * 1000;
  return [
    `${fmtRange(t - stepMs, t)} UTC · ${Number(m.y.toPrecision(4))}`,
    ...m.rules.map((r) => `• ${ruleDetail(r)}`),
    ...(m.source ? [`source: ${sourceText(m.source)}${m.source === "common_cause" ? " (a false alarm the chart in control expects)" : ""}`] : []),
  ].join("\n");
}

export function spcLegend(s: SpcSeries, b: SpcBaseline, supplementary = true): string {
  if (s.mode === "counts" && s.counts) return countLegend(s, b, supplementary);
  if (s.mode === "insufficient_data" || s.mode === "counts") return `No control limits: ${s.reason ?? "insufficient data"}.`;
  const reference = b.kind === "reference";
  const base = reference
    ? `baseline ${b.basis}, ${fmtRange(b.start_ms, b.end_ms)} UTC, not drawn; every point shown is judged`
    : b.basis === "stated" ? "stated baseline" : "baseline = first half (default)";
  const where = reference ? "" : "shaded ";
  const on = s.mode === "ar1_residuals" ? "AR(1) residuals (autocorrelated)" : "the standardised series";
  const seq = s.marginal === "baseline_ranks"
    ? `run rules on ${on}; deciding: beyond the baseline's range, EWMA and CUSUM on baseline ranks (the baseline is not near normal: distribution-free)`
    : `run rules, EWMA and CUSUM on ${on}`;
  const deciding = decidingRules(s);
  const nv = (s.violations ?? []).filter((v) => v.rules.some((r) => deciding.has(r))).length;
  const state = s.in_control === false ? "out of control" : s.in_control ? "in control" : "not judged";
  const sp = s.seasonal_profile;
  const seasonal = s.seasonal?.includes("profile") && sp
    ? ` · centre follows the operating profile's ${sp.model === "hour_of_week" ? "weekly" : "daily"} shape (${sp.history}, judged hours left out)`
    : s.seasonal?.includes("harmonics") ? " · centre includes a seasonal fit on the baseline" : "";
  const iv = limitIntervals(s);
  const unc = iv ? " · darker strips: 99% intervals of the centre and limits (from n_eff)" : "";
  const marks = supplementary ? "hollow: supplementary run rules" : "supplementary run rules hidden";
  const counts = sourceCounts(s.violations ?? []);
  const srcs = counts ? ` · signals: ${counts}` : "";
  return `Centre and 3σ band (the common-cause envelope) from the ${where}${base} only (n ${s.n_baseline}, n_eff ${s.n_eff_baseline}; σ = 1.4826·MAD, marginal)${seasonal}${unc} · ${seq} · ${state}: ${nv} point${nv === 1 ? "" : "s"} flagged by deciding rules (filled), ${marks}${srcs}; hover a point for its rules`;
}
