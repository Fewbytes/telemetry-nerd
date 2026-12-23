import { describe, expect, it } from "vitest";
import type { PanelData } from "./api";
import { DIST_VIEWS } from "./distTitle";
import { KIND_LABELS } from "./groups";
import { GROUP_KEYS, HOW_TO_READ, HOW_TO_READ_KEYS, LAYER_KEYS, groupHowToRead, howToRead, howToReadKeys, type PanelViews } from "./howToRead";
import { FLEET_VIEWS, HEAT_VIEWS } from "./panelNotes";
import { LITTLES_VIEWS } from "../chart/littles";
import { SEASONAL_VIEWS } from "../chart/seasonal";

// @ts-expect-error node typings are not a dependency; vitest runs under node
const { readFileSync } = (await import("node:fs")) as { readFileSync: (u: URL, enc: string) => string };
const api = readFileSync(new URL("./api.ts", import.meta.url), "utf8");

/** The `kind` literals of the PanelData union, read from api.ts: a new panel kind shows up here. */
function panelKinds(): string[] {
  const union = /export type PanelData = ([^;]+);/.exec(api)?.[1] ?? "";
  return union.split("|").map((t) => t.trim()).map((name) => {
    const body = new RegExp(`interface ${name}\\b[^{]*\\{([\\s\\S]*?)\\n\\}`).exec(api)?.[1]
      ?? new RegExp(`interface ${name}\\b[^{]*\\{(.*)\\}`).exec(api)?.[1] ?? "";
    const kind = /kind: "([a-z_]+)"/.exec(body)?.[1];
    if (!kind) throw new Error(`no kind literal for ${name}`);
    return kind;
  });
}

const sentences = (t: string): number => t.split(/(?<=[.!?]"?)\s+(?=[A-Z"(×▾])/).length;

const views = (o: Partial<PanelViews> = {}): PanelViews => ({
  heat: "heatmap", dist: "histogram", fleet: "band", littles: [], seasonal: [],
  indexed: false, filtered: false, marginal: false, annotations: false, ...o,
});
const panel = (o: Record<string, unknown>): PanelData => ({ dataset: { representation: "bucket_agg" }, series: [], ...o }) as unknown as PanelData;

describe("how to read: every chart type has a text", () => {
  it("covers every panel kind the API can send", () => {
    const kinds = panelKinds();
    expect(kinds.length).toBeGreaterThanOrEqual(12);
    expect(Object.keys(HOW_TO_READ_KEYS).sort()).toEqual([...kinds].sort());
  });

  it("covers every view toggle of the kinds that have them", () => {
    expect(HOW_TO_READ_KEYS.histogram).toEqual(DIST_VIEWS.map((v) => `histogram.${v}`));
    expect(HOW_TO_READ_KEYS.heatmap).toEqual(HEAT_VIEWS.map((v) => `heatmap.${v}`));
    expect(HOW_TO_READ_KEYS.fleet).toEqual(FLEET_VIEWS.map((v) => `fleet.${v}`));
    expect(HOW_TO_READ_KEYS.littles).toEqual(LITTLES_VIEWS.map((v) => `littles.${v}`));
    expect(HOW_TO_READ_KEYS.seasonal).toEqual(SEASONAL_VIEWS.map((v) => `seasonal.${v}`));
  });

  it("has a text for every key, and no text without a key", () => {
    const keys = [...Object.values(HOW_TO_READ_KEYS).flat(), ...LAYER_KEYS, ...GROUP_KEYS];
    for (const k of keys) {
      expect(HOW_TO_READ[k], k).toBeDefined();
      expect(HOW_TO_READ[k].title.length, k).toBeGreaterThan(0);
    }
    expect(Object.keys(HOW_TO_READ).sort()).toEqual([...new Set(keys)].sort());
  });

  it("keeps chart texts to 2-5 sentences and notes short", () => {
    for (const k of Object.values(HOW_TO_READ_KEYS).flat()) {
      const n = sentences(HOW_TO_READ[k].text);
      if (k === "spc.insufficient") continue; // a chart with nothing on it beyond the series
      expect(n, `${k}: ${n} sentences`).toBeGreaterThanOrEqual(2);
      expect(n, `${k}: ${n} sentences`).toBeLessThanOrEqual(5);
    }
    for (const k of [...LAYER_KEYS, ...GROUP_KEYS]) expect(sentences(HOW_TO_READ[k].text), k).toBeLessThanOrEqual(3);
  });

  it("has a group text for every binding kind", () => {
    for (const kind of Object.keys(KIND_LABELS)) expect(groupHowToRead(kind).key).toBe(`group.${kind}`);
    expect(groupHowToRead("something_new").key).toBe("group");
  });
});

describe("how to read: the text follows the panel's kind and active view", () => {
  it("a distribution panel switches with its view", () => {
    const d = panel({ kind: "histogram", mark: "histogram" });
    for (const v of DIST_VIEWS) expect(howToReadKeys(d, views({ dist: v }))).toEqual([`histogram.${v}`]);
    expect(howToRead(d, views({ dist: "ccdf" }))[0].title).toBe("CCDF");
  });

  it("supplied columns are columns, not time ranges", () => {
    const d = panel({ kind: "histogram", mark: "qq", dataset: { representation: "samples" } });
    const [t] = howToRead(d, views({ dist: "qq" }));
    expect(t.text).toContain("two columns");
    expect(t.text).not.toContain("time range");
  });

  it("heatmap and fleet views", () => {
    const h = panel({ kind: "heatmap", mark: "heatmap" });
    expect(howToReadKeys(h, views({ heat: "percentiles" }))).toEqual(["heatmap.percentiles"]);
    const f = panel({ kind: "fleet" });
    expect(howToReadKeys(f, views({ fleet: "cloud", annotations: true }))).toEqual(["fleet.cloud", "layer.annotations"]);
  });

  it("a time panel: percentile lines, indexed and filtered views, and the layers it drew", () => {
    const t = panel({
      kind: "time",
      series: [{ id: "a" }, { id: "o", summary: { kind: "others" } }],
      bucket_state: [{ id: "a" }],
      overlays: {
        flags: { normal: true, limit: true, ghost: false },
        normal: { available: true, series: { a: {} } },
        limit: { available: true, lines: [{ value: 1 }] },
        ghost: { available: true, loaded: true, series: [{ id: "a" }] },
      },
    });
    expect(howToReadKeys(t, views({ indexed: true, marginal: true }))).toEqual(
      ["time", "time.indexed", "layer.others", "layer.normal", "layer.lines", "layer.rug", "layer.marginal"],
    );
    const q = panel({ kind: "time", dataset: { representation: "quantile" }, filter: {} });
    expect(howToReadKeys(q, views({ filtered: true }))).toEqual(["time.quantile", "time.filtered"]);
  });

  it("SPC: one text per chart mode its facets use", () => {
    const s = panel({ kind: "spc", series: [{ mode: "counts", counts: {} }, { mode: "ar1_residuals" }, { mode: "individuals" }] });
    expect(howToReadKeys(s, views())).toEqual(["spc.individuals", "spc.counts"]);
    expect(howToReadKeys(panel({ kind: "spc", series: [{ mode: "insufficient_data" }] }), views())).toEqual(["spc.insufficient"]);
  });

  it("Little's law and seasonal facets: the views they show, verdict / cycles before any report", () => {
    const l = panel({ kind: "littles" });
    expect(howToReadKeys(l, views())).toEqual(["littles.verdict"]);
    expect(howToReadKeys(l, views({ littles: ["raw", "raw"] }))).toEqual(["littles.raw"]);
    expect(howToReadKeys(l, views({ littles: ["verdict", "raw"] }))).toEqual(["littles.verdict", "littles.raw"]);
    const z = panel({ kind: "seasonal" });
    expect(howToReadKeys(z, views())).toEqual(["seasonal.overlay"]);
    expect(howToReadKeys(z, views({ seasonal: ["ratio"] }))).toEqual(["seasonal.ratio"]);
  });

  it("bars by scale, and the single-view kinds", () => {
    expect(howToReadKeys(panel({ kind: "bar", scale: "ratio" }), views())).toEqual(["bar.ratio"]);
    expect(howToReadKeys(panel({ kind: "bar" }), views())).toEqual(["bar.linear"]);
    for (const k of ["spectrum", "spectrogram", "sample_histogram", "sample_heatmap"]) {
      expect(howToReadKeys(panel({ kind: k }), views())).toEqual([k]);
    }
  });
});
