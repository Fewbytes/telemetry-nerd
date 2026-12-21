// Bar mark layout (spec section 3, Bar): pure geometry and rules, so the component only paints.
// Amounts encode length, so their baseline is zero: the value domain always contains 0 and is
// never truncated or logarithmic. Ratios (scale "ratio", declared by the caller) are the one
// exception the graphing guide rules (section 3 'Ratio vs baseline', section 4): a log axis centred
// on 1 with symmetric ends (x0.5 ... x2), bars growing from 1 up or down, a no-change line at 1.

import { valueTicks } from "./axis";
import type { ValueAxis } from "./heatmap";
import { fmtRatio, ratioRange, ratioTicks } from "./indexed";

export const BAR_HORIZONTAL_LABEL_CHARS = 12; // a longer label switches to horizontal bars
export const BAR_HORIZONTAL_COUNT = 12; // more bars than this switch to horizontal bars
export const BAR_VALUE_LABEL_COUNT = 12; // value labels on the bars up to this many

export const BAR_LABEL_CHAR_PX = 7; // 12px sans-serif, generous so the longest category label is never clipped
export const BAR_LABEL_PAD_PX = 10;
export const BAR_VALUE_ROOM_PX = 48; // beyond the longest bar (right when horizontal, above when vertical), for its value label

export type BarOrder = "descending" | "given";
/** "linear": amounts from a zero baseline. "ratio": values are ratios (a / b, now / baseline), all > 0. */
export type BarScale = "linear" | "ratio";

/** A missing value (`null`) is drawn as "no value", never as zero. `lo`/`hi`: an optional interval
 * the caller supplied for the value, drawn as a whisker. */
export interface BarInput { label: string; value: number | null; lo?: number | null; hi?: number | null }

/** A value-axis tick: where it sits as a fraction of the domain, and its label. */
export interface BarTick { at: number; label: string; value: number }

/** The scale's position function and ticks over the values (and interval ends) present. */
interface ValueScale { frac: (v: number) => number; domain: [number, number]; ticks: BarTick[]; reference: number; fmt: (v: number) => string }

const plain = (v: number): string => String(Number(v.toPrecision(6)));

function valueScale(values: number[], scale: BarScale, domain?: [number, number]): ValueScale {
  if (scale === "ratio") {
    const [lo, hi] = domain ?? ratioRange(values);
    const span = Math.log(hi) - Math.log(lo);
    const frac = (v: number) => (Math.log(v) - Math.log(lo)) / span;
    const ticks = ratioTicks(hi).filter((t) => t >= lo * (1 - 1e-9) && t <= hi * (1 + 1e-9));
    return { frac, domain: [lo, hi], reference: 1, fmt: fmtRatio, ticks: ticks.map((t) => ({ at: frac(t), label: fmtRatio(t), value: t })) };
  }
  const lo = domain ? domain[0] : Math.min(0, ...values), hi = domain ? domain[1] : Math.max(0, ...values);
  const width = hi - lo || 1;
  const frac = (v: number) => (v - lo) / width;
  const ticks = hi > lo ? valueTicks({ kind: "linear", min: lo, max: hi } as ValueAxis) : [0];
  return { frac, domain: [lo, hi], reference: 0, fmt: plain, ticks: ticks.map((t) => ({ at: frac(t), label: plain(t), value: t })) };
}

const valuesOf = (rows: BarInput[]): number[] =>
  rows.flatMap((r) => [r.value, r.lo, r.hi].filter((v): v is number => v !== null && v !== undefined));

export interface Bar {
  label: string;
  value: number | null;
  /** extent along the value axis as fractions of the domain (0 = domain low, 1 = domain high); null: no bar */
  span: [number, number] | null;
  /** the value as its label reads ("412", "×1.8") */
  text: string;
  /** the caller's interval for the value as fractions of the domain; null: none supplied */
  whisker: [number, number] | null;
}

export interface BarLayout {
  orientation: "horizontal" | "vertical";
  bars: Bar[];
  domain: [number, number];
  /** where the baseline sits, as a fraction of the domain: 0 for amounts, 1 (no change) for ratios */
  baseline: number;
  scale: BarScale;
  /** value-axis ticks, the baseline among them */
  ticks: BarTick[];
  valueLabels: boolean;
  /** "view as table": the same rows in drawn order */
  table: { label: string; value: string }[];
}

/** `domain`: a shared value domain (grouped bars), else the rows' own extent with the baseline included
 * (and, for ratios, symmetric about 1). */
export function layoutBars(rows: BarInput[], order: BarOrder, domain?: [number, number], scale: BarScale = "linear"): BarLayout {
  const ordered = order === "given"
    ? rows
    : [...rows].sort((a, b) => (b.value ?? -Infinity) - (a.value ?? -Infinity)); // stable; missing last
  const sc = valueScale(valuesOf(ordered), scale, domain);
  const ref = sc.reference;
  const bars: Bar[] = ordered.map((r) => ({
    ...r,
    span: r.value === null ? null : [sc.frac(Math.min(ref, r.value)), sc.frac(Math.max(ref, r.value))],
    text: r.value === null ? "no value" : sc.fmt(r.value),
    whisker: r.value === null || r.lo == null || r.hi == null ? null : [sc.frac(r.lo), sc.frac(r.hi)],
  }));
  const interval = (r: BarInput) => (r.lo == null || r.hi == null ? "" : ` [${sc.fmt(r.lo)}, ${sc.fmt(r.hi)}]`);
  return {
    orientation: rows.some((r) => r.label.length > BAR_HORIZONTAL_LABEL_CHARS) || rows.length > BAR_HORIZONTAL_COUNT
      ? "horizontal" : "vertical",
    bars,
    domain: sc.domain,
    baseline: sc.frac(ref),
    scale,
    ticks: sc.ticks,
    valueLabels: rows.length <= BAR_VALUE_LABEL_COUNT,
    table: ordered.map((r) => ({ label: r.label, value: r.value === null ? "no value" : `${sc.fmt(r.value)}${interval(r)}` })),
  };
}

export interface BarSeries { label: string; rows: BarInput[] }

export interface BarGroupLayout {
  orientation: BarLayout["orientation"];
  seriesLabels: string[];
  /** one entry per category; `bars` holds one bar per series, in series order */
  categories: { label: string; bars: Bar[] }[];
  baseline: number;
  scale: BarScale;
  ticks: BarTick[];
  valueLabels: boolean;
  /** "view as table": a row per category, a value per series */
  table: { label: string; values: string[] }[];
}

/** Grouped bars: every series shares the category labels, the value domain and the baseline, so one
 * category's bars sit side by side and are comparable by length. One series is the plain bar chart.
 * Value labels show up to BAR_VALUE_LABEL_COUNT categories, whatever the number of series. */
export function layoutBarGroups(series: BarSeries[], order: BarOrder, scale: BarScale = "linear"): BarGroupLayout {
  const domain = valueScale(series.flatMap((s) => valuesOf(s.rows)), scale).domain;
  const layouts = series.map((s) => layoutBars(s.rows, order, domain, scale));
  const first = layouts[0];
  return {
    orientation: first.orientation,
    seriesLabels: series.map((s) => s.label),
    categories: first.bars.map((b, i) => ({ label: b.label, bars: layouts.map((l) => l.bars[i]) })),
    baseline: first.baseline,
    scale,
    ticks: first.ticks,
    valueLabels: first.valueLabels,
    table: first.table.map((t, i) => ({ label: t.label, values: layouts.map((l) => l.table[i].value) })),
  };
}

/** Width reserved left of horizontal bars for the longest category label. */
export const barLabelGutterPx = (bars: { label: string }[]): number =>
  Math.max(0, ...bars.map((b) => b.label.length)) * BAR_LABEL_CHAR_PX + BAR_LABEL_PAD_PX;
