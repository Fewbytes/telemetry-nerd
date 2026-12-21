import { describe, expect, it, vi } from "vitest";
import { POINT_SIZES, REFERENCE_COLOR, SPARSE_GAP_DIAMETERS, SPARSE_POINT_SIZE, applyPointSize, drawsAsPoints, drawsMarkers, isolatedPointsFilter, seriesName, stepify, toUplot, withPointsMode, type Grid } from "./toUplot";
import { shortNamer } from "./seriesNames";
import type { SeriesData } from "../lib/api";
import type uPlot from "uplot";

const s = (id: string, labels: Record<string, string>, ts: number[], v: number[]): SeriesData => ({
  id, labels, ts, avg: v, min: v.map((x) => x - 1), max: v.map((x) => x + 1), count: v.map(() => 4),
});

describe("toUplot", () => {
  it("aligns series on the union of timestamps with nulls for gaps", () => {
    const m = toUplot([s("a", { i: "a" }, [1000, 2000], [1, 2]), s("b", { i: "b" }, [2000, 3000], [5, 6])]);
    expect(m.data[0]).toEqual([1, 2, 3]); // seconds
    expect(m.data[1]).toEqual([1, 2, null]); // a avg
    expect(m.data[4]).toEqual([null, 5, 6]); // b avg
    expect(m.points).toBe(6);
  });

  it("puts a null at a hole in the data so the line is not bridged", () => {
    const grid = { start: 1000, end: 4000, step: 1000 };
    const m = toUplot([s("a", { i: "a" }, [1000, 2000, 4000], [1, 2, 4])], grid, { stepped: false });
    expect(m.data[0]).toEqual([1, 2, 3, 4]);
    expect(m.data[1]).toEqual([1, 2, null, 4]);
    expect(m.data[2]).toEqual([0, 1, null, 3]); // min
  });

  it("aligns the grid start up to the effective step and keeps off-grid data", () => {
    const m = toUplot([s("a", { i: "a" }, [2000, 6000], [1, 2])], { start: 1500, end: 5000, step: 2000 }, { stepped: false });
    expect(m.data[0]).toEqual([2, 4, 6]);
    expect(m.data[1]).toEqual([1, null, 2]);
  });

  it("draws a declared interval (code output) as the band, the min/max faint when given", () => {
    const iv: SeriesData = { ...s("a", { i: "a" }, [1000, 2000], [5, 6]), min: [null, null], max: [null, null], count: [null, null], lo: [4, 5.5], hi: [7, 6.5] };
    const m = toUplot([iv]);
    expect(m.data.slice(1)).toEqual([[5, 6], [4, 5.5], [7, 6.5]]);
    expect(m.bands).toEqual([{ series: [3, 2], fill: expect.stringMatching(/^rgba\(/) }]);
    expect(m.series[2].label).toBe('total lo');
    const both = toUplot([{ ...iv, min: [3, 5], max: [8, 7] }]);
    expect(both.data.length).toBe(6); // + dotted min/max, no second band
    expect(both.bands.length).toBe(1);
    expect(both.legendHidden).toEqual([2, 3, 4, 5]);
  });

  it("builds a min/max band per series and never spans gaps", () => {
    const m = toUplot([s("a", { i: "a" }, [1000], [1])]);
    expect(m.bands).toEqual([{ series: [3, 2], fill: expect.stringMatching(/^rgba\(/) }]);
    expect(m.series[1].spanGaps).toBe(false);
  });
});

describe("isolatedPointsFilter", () => {
  const u = (data: (number | null)[]) => ({ data: [[], data] }) as unknown as uPlot;

  it("marks a sample flanked by nulls on both sides when auto-show is off", () => {
    expect(isolatedPointsFilter!(u([null, 1, null, 2, 3, null]), 1, false)).toEqual([1]);
  });

  it("marks an isolated sample at either edge of the series", () => {
    expect(isolatedPointsFilter!(u([1, null, null, null, 2]), 1, false)).toEqual([0, 4]);
  });

  it("returns null when there is nothing isolated", () => {
    expect(isolatedPointsFilter!(u([1, 2, 3]), 1, false)).toBeNull();
    expect(isolatedPointsFilter!(u([null, null]), 1, false)).toBeNull();
  });

  it("without stored indices defers to the default show-all behaviour when density already shows markers", () => {
    expect(isolatedPointsFilter!(u([null, 1, null]), 1, true)).toBeNull();
  });
});

describe("toUplot isolated points", () => {
  it("wires the isolated-point filter onto the main series so a lone sample between gaps stays visible", () => {
    const m = toUplot([s("a", { i: "a" }, [1000, 2000, 3000], [1, 2, 3])]);
    expect(m.series[1].points?.filter).toBe(isolatedPointsFilter);
  });
});

describe("toUplot isolated points on a stepped grid", () => {
  const grid: Grid = { start: 0, end: 20_000, step: 1000 };
  const run = (m: ReturnType<typeof toUplot>, i = 1) => isolatedPointsFilter!({ data: m.data, series: m.series, valToPos: (v: number) => v } as unknown as uPlot, i, false);

  it("marks a lone sample at its bucket end (right edge) although stepify gives it a twin", () => {
    const m = toUplot([s("a", { i: "a" }, [2000, 6000, 7000, 12000], [1, 2, 3, 4])], grid);
    const idx = run(m);
    expect(idx).not.toBeNull();
    expect(idx!.map((i) => m.data[0][i])).toEqual([2, 12]); // seconds; 6000/7000 are connected
    expect(idx!.map((i) => m.data[1][i])).toEqual([1, 4]);
  });

  it("marks nothing when no sample is isolated", () => {
    const m = toUplot([s("a", { i: "a" }, [1000, 2000, 3000], [1, 2, 3])], grid);
    expect(run(m)).toBeNull();
  });

  it("still marks on an unstepped grid", () => {
    const m = toUplot([s("a", { i: "a" }, [2000, 6000], [1, 2])], grid, { stepped: false });
    expect(run(m)!.map((i) => m.data[0][i])).toEqual([2, 6]);
  });
});

describe("seriesName", () => {
  it("formats labels PromQL-style", () => {
    expect(seriesName({ __name__: "up", job: "api", a: "1" })).toBe('up{a="1",job="api"}');
    expect(seriesName({})).toBe("{}");
  });
});

describe("toUplot quantile mode", () => {
  it("draws quantiles without envelope and fades low-n buckets", () => {
    const q: SeriesData = {
      id: "a", labels: { r: "x" }, ts: [1000, 2000, 3000],
      avg: [34, 0.6, 0.7], min: [34, 0.6, 0.7], max: [34, 0.6, 0.7], count: [13, 2328, 400],
    };
    const m = toUplot([q], undefined, { quantile: true, nMin: 200 });
    expect(m.series.length).toBe(3); // x + solid + faded
    expect(m.bands).toEqual([]);
    expect(m.data[1]).toEqual([null, 0.6, 0.7]);
    expect(m.data[2]).toEqual([34, null, null]);
    expect(String(m.series[2].label)).toContain("n<200");
  });

  it("without nMin draws every value solid", () => {
    const q: SeriesData = {
      id: "a", labels: {}, ts: [1000], avg: [1], min: [1], max: [1], count: [1],
    };
    const m = toUplot([q], undefined, { quantile: true, nMin: null });
    expect(m.series.length).toBe(2);
    expect(m.data[1]).toEqual([1]);
  });
});

describe("toUplot legend", () => {
  it("hides envelope edges from the legend and shows them on the value row", () => {
    const m = toUplot([s("a", { i: "a" }, [1000, 2000], [1, 2])]);
    expect(m.legendHidden).toEqual([2, 3]); // min, max of the only series
    const value = m.series[1].value as (u: unknown, v: number | null, si: number, i: number | null) => string;
    expect(value(null, 1, 1, 0)).toBe("1 [0–2]");
    expect(value(null, null, 1, null)).toBe("--");
  });
  it("hides the faded low-n twin in quantile mode", () => {
    const q: SeriesData = {
      id: "a", labels: {}, ts: [1000], avg: [1], min: [1], max: [1], count: [1],
    };
    expect(toUplot([q], undefined, { quantile: true, nMin: 200 }).legendHidden).toEqual([2]);
  });
});

describe("toUplot filter context", () => {
  const base = { id: "a", labels: { job: "x" }, ts: [0, 60e3, 120e3], avg: [1, 2, 3], min: [1, 2, 3], max: [1, 2, 3], count: [1, 1, 1] };
  it("raw context is drawn first and faint; edge spans become a dashed twin", () => {
    const m = toUplot([base], undefined, {
      context: { role: "raw", series: [{ ...base, avg: [0, 5, 0], min: [0, 5, 0], max: [0, 5, 0] }] },
      edges: [[0, 0]],
    });
    expect(String(m.series[1].label)).toContain("raw");
    expect(String(m.series[1].stroke)).toMatch(/rgba\(.*0\.35/);
    expect(m.series.some((x) => x.dash && String(x.label).includes("edge"))).toBe(true);
    // the edge point is moved from the solid line to the twin
    const solid = m.series.findIndex((x) => x.label === 'total');
    expect(m.data[solid][0]).toBeNull();
  });
  it("removed part is a dashed line over the main series", () => {
    const m = toUplot([base], undefined, { context: { role: "removed", series: [{ ...base, avg: [9, 9, 9] }] } });
    expect(m.series.some((x) => x.dash && String(x.label).includes("removed"))).toBe(true);
  });
});

describe("stepify", () => {
  it("keeps x strictly ascending when an off-grid x is within one step of its predecessor", () => {
    const out = stepify([[60, 90, 180], [1, 2, 3]], 60);
    const x = out[0] as number[];
    expect(x.every((v, i) => i === 0 || v > x[i - 1])).toBe(true);
    expect(x[2]).toBeCloseTo(60.001);
  });
  it("a bucket 1ms after its predecessor is one point, not a zero-width plateau", () => {
    const out = stepify([[60, 60.001, 120], [1, 2, 3]], 60);
    const x = out[0] as number[];
    expect(x.every((v, i) => i === 0 || v > x[i - 1])).toBe(true);
    expect(x[1]).toBe(60);
    expect(x[2]).toBeCloseTo(60.001, 6);
    expect(out[1]).toEqual([1, 1, 2, 3, 3]);
    expect(x).toHaveLength(5);
  });
  it("draws each bucket across its interval and keeps lone buckets visible", () => {
    const out = stepify([[60, 120, 180], [1, null, 3]], 60);
    expect(out[0]).toEqual([0, 60, 60.001, 120, 120.001, 180]); // first left edge is the true start
    expect(out[1]).toEqual([1, 1, null, null, 3, 3]);
  });
});

it("steps by default when a grid is given, but counts buckets for the render budget", () => {
  const grid = { start: 60_000, end: 120_000, step: 60_000 };
  const m = toUplot([s("a", { i: "a" }, [60_000, 120_000], [1, 2])], grid);
  expect(m.data[0]).toEqual([0, 60, 60.001, 120]);
  expect(m.data[1]).toEqual([1, 1, 2, 2]);
  expect(m.points).toBe(2);
});

it("legend envelope reads the bucket under a stepped (doubled) index", () => {
  const grid = { start: 60_000, end: 180_000, step: 60_000 };
  const m = toUplot([s("a", { i: "a" }, [60_000, 120_000, 180_000], [10, 20, 30])], grid);
  const value = m.series[1].value as (u: unknown, v: number | null, si: number, i: number | null) => string;
  // bucket 3 (avg 30, min 29, max 31) occupies doubled indices 4 and 5
  for (const i of [4, 5]) expect(value({}, 30, 1, i)).toMatch(/29.*31/);
  for (const i of [0, 1]) expect(value({}, 10, 1, i)).toMatch(/9.*11/);
});

describe("short legend names", () => {
  it("labels each row by what distinguishes it and keeps the full selector for hover", () => {
    const m = toUplot([s("a", { __name__: "m", i: "a" }, [1000], [1]), s("b", { __name__: "m", i: "b" }, [1000], [2])]);
    expect(m.series.slice(1).map((x) => x.label)).toEqual(["a", "a min", "a max", "b", "b min", "b max"]);
    expect(m.fullNames).toEqual(["", ...['m{i="a"}', 'm{i="b"}'].flatMap((n) => [n, n, n])]);
  });
});

describe("others band (14y)", () => {
  it("draws the summary of the series not drawn as lines in grey, dashed, saying what it pools", () => {
    const others: SeriesData = {
      ...s("others", {}, [1000, 2000], [2, 3]), reporting: [3, 3],
      summary: { kind: "others", members: 3, names: ["cart", "ad", "email"], more: 0, line: "median", band: "min-max" },
    };
    const m = toUplot([s("a", { service: "checkout" }, [1000, 2000], [5, 6]), others], undefined, { palette: ["#111111"] });
    const line = m.series[4];
    expect(line.label).toBe("others (3 series): median, min–max");
    expect(line.stroke).toBe(REFERENCE_COLOR);
    expect(line.dash).toEqual([6, 3]);
    expect(m.series[1].label).toBe('total');
    expect(m.series[1].dash).toBeUndefined();
    expect(m.bands).toHaveLength(2); // the others keep their min–max envelope
  });
});

describe("panel-wide names and full-selector rows", () => {
  it("a subset drawn with the full set's namer keeps the full-set names", () => {
    const all = [s("a", { __name__: "m", i: "a" }, [1000], [1]), s("b", { __name__: "m", i: "b" }, [1000], [2])];
    const namer = shortNamer(all.map((x) => x.labels));
    expect(toUplot([all[1]], undefined, { namer }).series[1].label).toBe("b");
    // without the namer the lone series is named from itself (the old, view-dependent behaviour)
    expect(toUplot([all[1]]).series[1].label).toBe("m");
  });

  it("every row (band, ghost, raw twin, min/max) maps to its own series' full selector", () => {
    const a = s("a", { i: "a" }, [1000, 2000], [1, 2]);
    const b = s("b", { i: "b" }, [1000, 2000], [3, 4]);
    const m = toUplot([a, b], undefined, {
      overlays: {
        normal: { a: { ts: [1000, 2000], lo: [0, 1], hi: [2, 3] }, b: { ts: [1000, 2000], lo: [2, 3], hi: [4, 5] } },
        ghost: [{ id: "b", ts: [1000, 2000], avg: [3, 3], count: [4, 4] }],
      } as never,
      context: { role: "raw", series: [a, b] },
    });
    const own = (label: string) => m.series.findIndex((x) => x.label === label);
    let prev = "";
    m.series.forEach((x, i) => {
      if (i === 0) return;
      const label = String(x.label);
      // blank-labelled helper rows (raw twin's min/max) belong to the row before them
      const expected = label.startsWith("a") ? '{i="a"}' : label.startsWith("b") ? '{i="b"}' : label === "" ? prev : "";
      prev = expected;
      expect(m.fullNames[i], label).toBe(expected);
    });
    expect(own("a normal low")).toBeGreaterThan(0);
    expect(own("b last week")).toBeGreaterThan(0);
    expect(m.fullNames).toHaveLength(m.series.length);
  });
});



// How a series is drawn at a rendered width: points when sparse, a line when dense, isolated samples always marked.
describe("points or line by rendered spacing", () => {
  const DAY = 86_400_000;
  const W = 1000; // plot width, CSS px
  /** a stub of the plot: x scale from 0 to the grid end, `width` px wide */
  const plot = (m: ReturnType<typeof toUplot>, g: Grid, width = W) =>
    ({
      series: m.series, data: m.data,
      valToPos: (v: number) => (v * 1000 * width) / (g.end - g.start),
    }) as unknown as uPlot;
  const monthly = Array.from({ length: 60 }, (_, i) => i * 30 * DAY);
  const mon = (g: Grid, opts = {}) => toUplot([s("m", { i: "m" }, monthly, monthly.map((_, i) => i))], g, opts);
  const fine: Grid = { start: 0, end: 60 * 30 * DAY, step: 2 * DAY };
  const matched: Grid = { start: 0, end: 60 * 30 * DAY, step: 30 * DAY };

  it("draws monthly samples as points on a 2-day grid and on a monthly grid alike", () => {
    for (const g of [fine, matched]) {
      const m = mon(g);
      const u = plot(m, g);
      expect(drawsAsPoints(u, 1), `step ${g.step}`).toBe(true);
      const idx = isolatedPointsFilter!(u, 1, false)!;
      expect(idx.length).toBe(60); // one marker per sample, none on a twin
      expect(idx.map((i) => m.data[1][i])).toEqual(monthly.map((_, i) => i));
    }
  });

  it("hides the path of a series drawn as points and keeps it for a dense one", () => {
    const m = mon(matched);
    const base = vi.fn(() => null);
    withPointsMode(m.series, base as never);
    expect(m.series[1].paths!(plot(m, matched), 1, 0, 1)).toBeNull();
    expect(base).not.toHaveBeenCalled();
    m.series[1].paths!(plot(m, matched, 100), 1, 0, 1); // 60 samples in 100px: dense
    expect(base).toHaveBeenCalled();
  });

  it("hides the min/max edge lines of a series drawn as points, keeping the band", () => {
    const m = mon(matched);
    const base = vi.fn(() => null);
    withPointsMode(m.series, base as never);
    expect(m.bands).toHaveLength(1);
    m.series[2].paths!(plot(m, matched), 2, 0, 1);
    m.series[3].paths!(plot(m, matched), 3, 0, 1);
    expect(base).not.toHaveBeenCalled();
    m.series[2].paths!(plot(m, matched, 100), 2, 0, 1); // dense again: edges are drawn
    expect(base).toHaveBeenCalledTimes(1);
  });

  it("draws a dense series as a line with no markers", () => {
    const ts = Array.from({ length: 200 }, (_, i) => i * 1000);
    const g: Grid = { start: 0, end: 199_000, step: 1000 };
    const m = toUplot([s("d", { i: "d" }, ts, ts.map((_, i) => i))], g);
    const u = plot(m, g);
    expect(drawsAsPoints(u, 1)).toBe(false);
    expect(isolatedPointsFilter!(u, 1, false)).toBeNull();
    expect(drawsMarkers(u)).toBe(false);
  });

  it("keeps a marker on an isolated sample of a dense line", () => {
    const ts = [...Array.from({ length: 200 }, (_, i) => i * 1000), 300_000];
    const g: Grid = { start: 0, end: 300_000, step: 1000 };
    const m = toUplot([s("d", { i: "d" }, ts, ts.map((_, i) => i))], g);
    const u = plot(m, g);
    expect(drawsAsPoints(u, 1)).toBe(false);
    const idx = isolatedPointsFilter!(u, 1, false)!;
    expect(idx.map((i) => m.data[0][i])).toEqual([300]);
    expect(drawsMarkers(u)).toBe(true);
  });

  it("flips at SPARSE_GAP_DIAMETERS marker diameters between samples, and re-evaluates on resize", () => {
    const ts = Array.from({ length: 11 }, (_, i) => i * 1000);
    const g: Grid = { start: 0, end: 10_000, step: 1000 };
    const m = toUplot([s("b", { i: "b" }, ts, ts.map((_, i) => i))], g);
    const edge = SPARSE_GAP_DIAMETERS * SPARSE_POINT_SIZE; // px between samples
    expect(drawsAsPoints(plot(m, g, 10 * edge), 1)).toBe(true); // exactly the threshold
    expect(drawsAsPoints(plot(m, g, 10 * edge - 1), 1)).toBe(false);
    applyPointSize(m.series, "S"); // smaller markers need less room
    expect(drawsAsPoints(plot(m, g, 10 * edge - 1), 1)).toBe(true);
  });

  it("uses the median gap: a few close samples do not turn a sparse series into a line", () => {
    const ts = [0, 1000, 100_000, 200_000, 300_000, 400_000];
    const g: Grid = { start: 0, end: 400_000, step: 1000 };
    const m = toUplot([s("b", { i: "b" }, ts, ts.map((_, i) => i))], g);
    expect(drawsAsPoints(plot(m, g), 1)).toBe(true);
  });

  it("points mode draws only samples, never across a gap", () => {
    const m = mon(matched);
    expect(isolatedPointsFilter!(plot(m, matched), 1, false)!.every((i) => m.data[1][i] != null)).toBe(true);
  });

  it("the user's size overrides the automatic one, in place, and null restores it", () => {
    const m = mon(matched, { pointSize: "XL" });
    const size = () => (m.series[1].points as { size: number }).size;
    expect(size()).toBe(POINT_SIZES.XL);
    applyPointSize(m.series, "L");
    expect(size()).toBe(POINT_SIZES.L);
    applyPointSize(m.series, null);
    expect(size()).toBe(SPARSE_POINT_SIZE);
    expect(m.series[2].points).toMatchObject({ show: false }); // envelope edge untouched
    expect(SPARSE_POINT_SIZE).toBeGreaterThanOrEqual(8);
  });
});
