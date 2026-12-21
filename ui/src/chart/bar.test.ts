import { expect, test } from "vitest";
import { BAR_LABEL_CHAR_PX, BAR_VALUE_ROOM_PX, barLabelGutterPx, layoutBarGroups, layoutBars, type BarInput } from "./bar";

const five: BarInput[] = [
  { label: "b", value: 3 }, { label: "a", value: 9 }, { label: "e", value: 1 },
  { label: "c", value: 7 }, { label: "d", value: 5 },
];

test("5 bars sort descending, sit on a zero baseline, and view-as-table has 5 rows in drawn order", () => {
  const l = layoutBars(five, "descending");
  expect(l.bars.map((b) => b.label)).toEqual(["a", "c", "d", "b", "e"]);
  expect(l.domain).toEqual([0, 9]);
  expect(l.baseline).toBe(0);
  expect(l.bars.every((b) => b.span![0] === 0)).toBe(true);
  expect(l.bars[0].span).toEqual([0, 1]);
  expect(l.orientation).toBe("vertical");
  expect(l.valueLabels).toBe(true);
  expect(l.table).toEqual([
    { label: "a", value: "9" }, { label: "c", value: "7" }, { label: "d", value: "5" },
    { label: "b", value: "3" }, { label: "e", value: "1" },
  ]);
});

test("order=given keeps the caller's order", () => {
  expect(layoutBars(five, "given").bars.map((b) => b.label)).toEqual(["b", "a", "e", "c", "d"]);
});

test("a negative value draws below the baseline and the domain still includes zero", () => {
  const l = layoutBars([{ label: "up", value: 6 }, { label: "down", value: -2 }], "descending");
  expect(l.domain).toEqual([-2, 6]);
  expect(l.baseline).toBe(0.25);
  expect(l.bars[1].span).toEqual([0, 0.25]);
  expect(l.bars[0].span).toEqual([0.25, 1]);
});

test("all-positive data is never truncated: a bar of 100 among 99..100 still starts at zero", () => {
  const l = layoutBars([{ label: "x", value: 100 }, { label: "y", value: 99 }], "descending");
  expect(l.domain[0]).toBe(0);
  expect(l.bars[1].span![0]).toBe(0);
});

test("a missing value is 'no value', not a zero-length bar, and sorts last", () => {
  const l = layoutBars([{ label: "gap", value: null }, { label: "a", value: 2 }], "descending");
  expect(l.bars.map((b) => b.label)).toEqual(["a", "gap"]);
  expect(l.bars[1].span).toBeNull();
  expect(l.table[1]).toEqual({ label: "gap", value: "no value" });
});

test("a label over 12 characters, or more than 12 bars, switches to horizontal", () => {
  expect(layoutBars([{ label: "x".repeat(12), value: 1 }], "given").orientation).toBe("vertical");
  expect(layoutBars([{ label: "x".repeat(13), value: 1 }], "given").orientation).toBe("horizontal");
  const many = Array.from({ length: 13 }, (_, i) => ({ label: `l${i}`, value: i }));
  expect(layoutBars(many, "given").orientation).toBe("horizontal");
  expect(layoutBars(many.slice(0, 12), "given").orientation).toBe("vertical");
});

test("value labels show with 12 bars and not with 13", () => {
  const many = Array.from({ length: 13 }, (_, i) => ({ label: `l${i}`, value: i }));
  expect(layoutBars(many.slice(0, 12), "given").valueLabels).toBe(true);
  expect(layoutBars(many, "given").valueLabels).toBe(false);
});

test("the label gutter fits the longest category label, so 'DomainNotConnected' is not clipped", () => {
  const l = layoutBars([{ label: "DomainNotConnected", value: 412 }, { label: "RateLimited", value: 90 }], "descending");
  expect(barLabelGutterPx(l.bars)).toBeGreaterThanOrEqual("DomainNotConnected".length * BAR_LABEL_CHAR_PX);
  expect(BAR_VALUE_ROOM_PX).toBeGreaterThan(String(412).length * BAR_LABEL_CHAR_PX); // the full-width bar's value label has room
});

test("grouped bars put each category's bars side by side on one shared domain and zero baseline", () => {
  const l = layoutBarGroups([
    { label: "incident", rows: [{ label: "a", value: 10 }, { label: "b", value: 2 }] },
    { label: "healthy day", rows: [{ label: "a", value: 5 }, { label: "b", value: 4 }] },
  ], "given");
  expect(l.seriesLabels).toEqual(["incident", "healthy day"]);
  expect(l.categories.map((c) => c.label)).toEqual(["a", "b"]);
  expect(l.categories[0].bars.map((b) => b.span)).toEqual([[0, 1], [0, 0.5]]); // same scale: 5 is half of 10
  expect(l.categories[1].bars.map((b) => b.span)).toEqual([[0, 0.2], [0, 0.4]]);
  expect(l.table).toEqual([{ label: "a", values: ["10", "5"] }, { label: "b", values: ["2", "4"] }]);
});

test("amounts get a labelled value axis from zero, with the baseline among the ticks", () => {
  const l = layoutBars(five, "descending");
  expect(l.scale).toBe("linear");
  expect(l.ticks.map((t) => t.value)).toEqual([0, 2, 4, 6, 8]);
  expect(l.ticks[0].at).toBe(0);
  expect(l.bars[0].text).toBe("9");
});

test("ratios sit on a log axis centred on 1: symmetric ends, bars grow from 1 up or down, x-labels", () => {
  const l = layoutBars([{ label: "up", value: 2 }, { label: "down", value: 0.5 }, { label: "same", value: 1 }], "given", undefined, "ratio");
  expect(l.scale).toBe("ratio");
  expect(l.baseline).toBeCloseTo(0.5); // 1 is the centre
  expect(l.domain[0] * l.domain[1]).toBeCloseTo(1); // symmetric: lo = 1 / hi
  const [up, down, same] = l.bars;
  expect(up.span![0]).toBeCloseTo(0.5);
  expect(down.span![1]).toBeCloseTo(0.5);
  expect(up.span![1] - 0.5).toBeCloseTo(0.5 - down.span![0]); // x2 and x0.5 are equal changes
  expect(same.span![1] - same.span![0]).toBeCloseTo(0);
  expect(l.ticks.map((t) => t.label)).toContain("×1");
  expect(l.ticks.map((t) => t.label)).toContain("×2");
  expect(l.ticks.map((t) => t.label)).toContain("×0.5");
  expect(l.bars.map((b) => b.text)).toEqual(["×2", "×0.5", "×1"]);
});

test("a ratio interval is a whisker on the same log axis and widens the domain to hold it", () => {
  const l = layoutBars([{ label: "a", value: 1.5, lo: 1.2, hi: 4 }], "given", undefined, "ratio");
  expect(l.domain[1]).toBeGreaterThanOrEqual(4);
  const [w0, w1] = l.bars[0].whisker!;
  expect(w0).toBeLessThan(l.bars[0].span![1]);
  expect(w1).toBeGreaterThan(l.bars[0].span![1]);
  expect(l.table[0].value).toBe("×1.5 [×1.2, ×4]");
});

test("grouped ratio bars: 12 categories of 2 series share one axis centred on 1 and keep their value labels", () => {
  const cats = Array.from({ length: 12 }, (_, i) => `unit ${i}`);
  const l = layoutBarGroups([
    { label: "2024/2021", rows: cats.map((c, i) => ({ label: c, value: 0.6 + i * 0.1 })) },
    { label: "2023/2021", rows: cats.map((c, i) => ({ label: c, value: 1.4 - i * 0.05 })) },
  ], "given", "ratio");
  expect(l.scale).toBe("ratio");
  expect(l.baseline).toBeCloseTo(0.5);
  expect(l.valueLabels).toBe(true); // 24 bars, 12 categories
  expect(l.ticks.length).toBeGreaterThanOrEqual(3);
  const sameDomain = l.categories.flatMap((c) => c.bars).every((b) => b.span![0] >= 0 && b.span![1] <= 1);
  expect(sameDomain).toBe(true);
});
