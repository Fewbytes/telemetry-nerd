import { fmtRange } from "./format";

/** The views of one distribution panel (its toggles); the panel's spec mark is the opening view. */
export const DIST_VIEWS = ["histogram", "ecdf", "quantile_curve", "ccdf", "qq"] as const;
export type DistView = (typeof DIST_VIEWS)[number];

/** The metric a histogram selector reads, without its bucket suffix and matchers. */
export function distMetric(selector: string | null | undefined): string {
  const name = (selector ?? "").trim().split("{")[0].trim();
  return name.replace(/_bucket$/, "") || "value";
}

/** "<metric> distribution, <time range>": the title of a view nobody asked a question of. */
export function neutralDistTitle(selector: string | null | undefined, windows: { start_ms: number; end_ms: number }[]): string {
  const metric = distMetric(selector);
  if (windows.length === 1) return `${metric} distribution, ${fmtRange(windows[0].start_ms, windows[0].end_ms)} UTC`;
  return `${metric} distribution, ${windows.length} time ranges`;
}

/**
 * The title of a distribution panel on `view` (beads uqxp, ferf): the question that view was
 * drawn to answer, else a neutral title (another view answers another question: the CCDF the
 * tail, not "how is it distributed"). A panel drawn before views carried questions keeps its
 * question on its opening view.
 */
export function distTitle(opts: {
  question: string; specMark: string; view: DistView;
  viewQuestions: Record<string, string> | null | undefined; neutral: string;
}): string {
  const vq = opts.viewQuestions ?? {};
  if (vq[opts.view]) return vq[opts.view];
  if (Object.keys(vq).length === 0 && opts.view === opts.specMark) return opts.question;
  return opts.neutral;
}
