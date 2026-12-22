import { describe, expect, it } from "vitest";
import type { PanelData, YContext } from "./api";
import { caveatText, contextNotes, describeShown, intervalLegend, isSuppliedSample, panelNotes, provenanceParts, provenanceText, shownWhat, shownWhatCompact, unitUnchecked } from "./panelNotes";

describe("panelNotes", () => {
  it("turns caveat keys into sentences and keeps unknown keys visible", () => {
    expect(caveatText("low_count", 200)).toContain("fewer than 200");
    expect(caveatText("something_new")).toBe("something_new");
  });
  it("explains the sample-rate caveats in plain words", () => {
    expect(caveatText("interval_differs")).toContain("own rate");
    expect(caveatText("interval_change")).toContain("sample rate changed");
  });
  it("explains ratios drawn as amount bars (t304)", () => {
    expect(caveatText("ratio_on_zero_baseline")).toContain("centred on ×1");
  });
  it("shows a source warning as an info note without the code prefix", () => {
    expect(caveatText("source_warning:PromQL info: odd name")).toBe("Source note: PromQL info: odd name");
    const notes = panelNotes(["source_warning:odd", "gaps"], { yScaledToData: false, nMin: null });
    expect(notes.map((n) => [n.kind, n.text])).toEqual([
      ["info", "Source note: odd"],
      ["caveat", expect.stringContaining("no data")],
    ]);
  });
  it("labels caveats about the instruments as measurement system (spec §5.4)", () => {
    const notes = panelNotes(["gaps", "heavy_tails"], {
      yScaledToData: false, nMin: null,
      located: [{ code: "untrusted_data", severity: "warn", message: "Data unknown for 5m.", where: null, source: "bucket_state" }],
    });
    expect(notes.map((n) => [n.key, n.source ?? null])).toEqual([
      ["gaps", "measurement_system"], ["heavy_tails", null], ["untrusted_data:0", "measurement_system"],
    ]);
  });
  it("adds the y-scale note as info, after the caveats", () => {
    const notes = panelNotes(["gaps"], { yScaledToData: true, nMin: null });
    expect(notes.map((n) => [n.kind, n.key])).toEqual([
      ["caveat", "gaps"],
      ["info", "y_scaled_to_data"],
    ]);
  });
  it("turns located caveats into notes with where, superseding the bare code", () => {
    const located = [{ code: "missing_data", severity: "warn" as const, message: "i1: no samples for 3m.",
      where: { spans: [[1, 2]] as [number, number][], series: ["s1"] }, source: "bucket_state" }];
    const notes = panelNotes(["missing_data", "settling"], { yScaledToData: false, nMin: null, located });
    expect(notes.map((n) => n.key)).toEqual(["settling", "missing_data:0"]);
    expect(notes[1]).toMatchObject({ kind: "caveat", text: "i1: no samples for 3m.", where: { series: ["s1"] } });
  });
  it("shows the line-budget cut: what is drawn and what the others band summarises (14y)", () => {
    const msg = "7 series exceed the line budget (5): drawn as lines are the 4 ... the other 3 (cart, ad, email) are one grey 'others' band.";
    const located = [{ code: "series_cut", severity: "info" as const, message: msg, where: null, source: "validator" }];
    const notes = panelNotes([], { yScaledToData: false, nMin: null, located });
    expect(notes).toEqual([{ kind: "info", key: "series_cut:0", text: msg, where: null }]);
    expect(caveatText("series_cut")).toContain("others");
  });
  it("has no notes when there is nothing to warn about", () => {
    expect(panelNotes([], { yScaledToData: false, nMin: null })).toEqual([]);
  });
});

describe("contextNotes (2as.10)", () => {
  const ctx = (o: Partial<YContext> = {}): YContext => ({
    natural_lo: null, natural_hi: null, bounds: null, bounds_origin: null, limit: null, profile: null, notes: [], ...o,
  });
  it("says what the reference range includes", () => {
    const [n] = contextNotes(ctx({ limit: { metric: "size_bytes", dataset: "d2", hi: 100, basis: "bounded_by" }, profile: { lo: 1, hi: 5, label: "normal range (30d)" } }));
    expect(n.key).toBe("y_reference");
    expect(n.text).toMatch(/normal range \(30d\).*physical limit size_bytes/);
  });
  it("reports what could not be applied, in plain words", () => {
    const notes = contextNotes(ctx({ notes: ["profile_pending: still computing", "limit_unavailable: size could not be fetched (boom)", "profile_unavailable: a histogram has no single operating range"] }));
    expect(notes.map((n) => n.key)).toEqual(["profile_pending", "limit_unavailable", "profile_unavailable"]);
    expect(notes[1].kind).toBe("caveat");
    expect(notes[2].text).toMatch(/histogram has no single operating range/);
  });
  it("stays quiet for derived expressions and for no context", () => {
    expect(contextNotes(ctx({ notes: ["natural_bounds_unknown: the expression is not a single metric"] }))).toEqual([]);
    expect(contextNotes(null)).toEqual([]);
  });
  it("replaces the no-reference note once a reference exists (the panel sets yScaledToData off)", () => {
    const notes = panelNotes([], { yScaledToData: false, nMin: null, yContext: ctx({ profile: { lo: 0, hi: 9, label: "normal" } }) });
    expect(notes.map((n) => n.key)).toEqual(["y_reference"]);
  });
});

describe("describeShown", () => {
  it("names the quantile and says it is never aggregated", () => {
    expect(describeShown({ representation: "quantile", quantile: 0.95 }, "1m")).toMatch(/^p95 at each 1m query step.*never aggregated/);
  });
  it("describes a fleet split into behaviour groups by its groups, not one band (oyi)", () => {
    const r = { representation: "bucket_agg" } as const;
    expect(describeShown(r, "1m", "fleet", "", "band", true)).toMatch(/behaviour groups.*per group.*own reference band/);
    expect(describeShown(r, "1m", "fleet", "", "quantiles", true)).toMatch(/behaviour groups.*per group.*25–75% band and median/);
    expect(describeShown(r, "1m", "fleet", "", "band", false)).toMatch(/^Fleet: the reference band the outlier tests judge against/);
    expect(describeShown(r, "1m", "fleet", "", "band", false)).not.toMatch(/σ/); // the formula is in the key, once
    expect(describeShown(r, "1m", "fleet", "", "quantiles", false)).toMatch(/^Fleet spread: .*lighter where missing members/);
    expect(caveatText("clustered")).toContain("each group has its own median ± 2σ/3σ zones");
  });
  it("describes the average-with-envelope default", () => {
    expect(describeShown({ representation: "bucket_agg" }, "30s")).toContain("min–max envelope");
  });
});

describe("distribution notes", () => {
it("explains distribution caveats in plain words", () => {
  const notes = panelNotes(["gaps", "low_count", "estimated_counts", "overflow"], { yScaledToData: false, nMin: 20, representation: "distribution" });
  expect(notes.map((n) => n.key)).toEqual(["gaps", "low_count", "estimated_counts", "overflow"]);
  expect(notes[0].text).toContain("hatched");
  expect(notes[1].text).toContain("fewer than 20 observations");
  expect(notes[2].text).toContain("extrapolat");
  expect(notes[3].text).toContain("largest bucket");
});
it("describes a distribution panel", () => {
  expect(describeShown({ representation: "distribution", quantile: null, scheme: { kind: "classic", edges: [0.1, 1], schema: null, per_decade: null, description: "classic le buckets: 0.1, 1" } }, "1m"))
    .toContain("classic le buckets: 0.1, 1");
});
});

describe("y view notes", () => {
  it("a selected y-view replaces the scaled-to-data note and carries Claude's reason", () => {
    const notes = panelNotes([], {
      yScaledToData: true, nMin: 200,
      yView: { label: "meaningful", reason: "one n=13 bucket squashes the rest", author: "claude", refused: null },
    });
    expect(notes.map((n) => n.key)).toEqual(["y_view"]);
    expect(notes[0].text).toBe('Y view "meaningful" (suggested by Claude): one n=13 bucket squashes the rest');
  });
  it("a refused view is a caveat", () => {
    const notes = panelNotes([], { yScaledToData: true, nMin: null,
      yView: { label: "log", reason: null, author: "user", refused: "log: log needs every value > 0 (min 0)" } });
    expect(notes.map((n) => [n.kind, n.key])).toEqual([["caveat", "y_view_refused"], ["info", "y_scaled_to_data"]]);
  });
});

describe("marginal notes", () => {
  it("an active marginal always states its basis, n and who chose it", () => {
    const notes = panelNotes([], { yScaledToData: false, nMin: null,
      marginal: { what: "per-step values (1m means of scrape samples): scrape samples, not requests",
                  ref: "previous window", n: [122, 7], nMin: 20, author: "claude", reason: "did it shift?" } });
    expect(notes.map((n) => [n.kind, n.key])).toEqual([["info", "marginal"], ["caveat", "marginal_low_n"]]);
    expect(notes[0].text).toBe("Marginal (right): per-step values (1m means of scrape samples): scrape samples, not requests. Filled = now (n=122), dashed = previous window (n=7). Chosen by Claude: did it shift?");
  });
});

describe("quantile estimator provenance", () => {
  it("names the estimator behind a percentile panel", () => {
    expect(describeShown({ representation: "quantile", quantile: 0.95, histogram: { selector: "x", by: [] } }, "1m")).toContain("histogram_quantile, linear interpolation");
    expect(describeShown({ representation: "quantile", quantile: 0.95 }, "1m")).toContain("as computed by the source");
  });
  it("words an Elasticsearch/OpenSearch percentile as a TDigest estimate over query-defined tiles, not a Prometheus query window", () => {
    const text = describeShown({ representation: "quantile", quantile: 0.95, query_language: "es_dsl" }, "1m");
    expect(text).toContain("TDigest");
    expect(text).toContain("query-defined tile");
    expect(text).not.toContain("query window");
    expect(text).not.toContain("quantile_over_time");
  });
});

describe("auto-charted panels (2as.14)", () => {
  it("say the rate is drawn, why, and how to get the running total", () => {
    const notes = panelNotes([], { yScaledToData: false, nMin: null, auto: { transform: "rate", source_dataset: "d3", reason: "m is a counter (a running total); its per-second rate is drawn" } });
    expect(notes.map((n) => n.key)).toEqual(["auto_rate"]);
    expect(notes[0].text).toMatch(/Shown as a rate: m is a counter/);
    expect(notes[0].text).toMatch(/dataset d3/);
    expect(notes[0].text).toMatch(/raw=true/);
  });
  it("no note for ordinary panels", () => {
    expect(panelNotes([], { yScaledToData: false, nMin: null, auto: null })).toEqual([]);
  });
});

describe("nonmergeable_aggregation (2as.31)", () => {
  it("has a short code with the worked example, not the code itself", () => {
    const t = caveatText("nonmergeable_aggregation");
    expect(t).toMatch(/already-computed percentile/);
    expect(t).toMatch(/60\.3 ms.*35\.8 ms.*68\.5%/);
    expect(t).not.toBe("nonmergeable_aggregation");
  });
});

describe("code outputs (tier-2)", () => {
  const producer = { kind: "code" as const, node: "c3", output: "smooth" };
  it("says the band is the declared interval, with level, kind and method", () => {
    expect(intervalLegend({ uncertainty: { method: "bootstrap percentile", level: 0.95, kind: "confidence" } }))
      .toBe("declared 95% confidence interval (bootstrap percentile)");
    expect(intervalLegend({ uncertainty: { exact: true } })).toBeNull();
    expect(intervalLegend({ uncertainty: null })).toBeNull();
    expect(describeShown({ representation: "bucket_agg", producer, uncertainty: { method: "OLS", level: 0.9, kind: "prediction" } }, "1m"))
      .toBe("Values per 1m bucket as output by code node c3 (line); band: declared 90% prediction interval (OLS).");
  });
  it("names the code node and its inputs as provenance, the source otherwise", () => {
    expect(provenanceText({ source: "vm", producer, parents: ["d1", "d2"] })).toBe("produced by code node c3 (output smooth) from d1, d2");
    expect(provenanceText({ source: "vm", producer: null })).toBe("vm");
  });
  it("explains no_uncertainty and unknown counts", () => {
    expect(caveatText("no_uncertainty")).toContain("unknown, not zero");
    expect(caveatText("input_uncertainty_unknown")).toContain("lower bound");
    expect(caveatText("uncertainty_not_propagated")).toContain("lower bound");
    expect(caveatText("counts_unknown")).toContain("unknown (not zero)");
  });
});

describe("provenanceParts", () => {
  it("splits around the code node id and is null for a source", () => {
    const d = { source: "default", producer: { kind: "code" as const, node: "c3", output: "x" }, parents: ["d1", "d2"] };
    const [a, node, b] = provenanceParts(d)!;
    expect(a + node + b).toBe(provenanceText(d));
    expect(node).toBe("c3");
    expect(a).toBe("produced by code node ");
    expect(provenanceParts({ source: "default", producer: null, parents: [] })).toBeNull();
  });
});

describe("binding views (czt.3)", () => {
  const producer = { kind: "binding" as const, op: "error_ratio", description: "errors / requests per step, Wilson interval" };
  it("describes an error share with its Wilson band and its inputs", () => {
    const u = { method: "Wilson score on counts = mean rate x step", level: 0.95, kind: "confidence" };
    expect(describeShown({ representation: "bucket_agg", producer, uncertainty: u }, "1m"))
      .toBe("Share of requests that failed per 1m bucket (errors ÷ requests, line); band: declared 95% confidence interval (Wilson score on counts = mean rate x step).");
    expect(provenanceText({ source: "vm", producer, parents: ["d1", "d2"] })).toBe("vm: errors / requests per step, Wilson interval from d1, d2");
    expect(provenanceParts({ source: "vm", producer, parents: [] })).toBeNull();
  });
});

describe("query-chosen (linear) bucket schemes", () => {
  const desc = "fixed-width buckets of 25 (offset 0), chosen by the query; each [lo, hi)";
  const scheme = { kind: "linear", edges: [], schema: null, per_decade: null, width: 25, offset: 0, description: desc };
  const classic = { kind: "classic", edges: [0.1, 1], schema: null, per_decade: null, description: "classic le buckets: 0.1, 1" };
  const dist = { representation: "distribution", quantile: null } as const;

  it("says heatmap bins are chosen by the query", () => {
    expect(describeShown({ ...dist, scheme }, "1m", "heatmap")).toBe(
      `Document counts per 1m column and value bucket (colour); bins chosen by the query (${desc}).`,
    );
  });
  it("says histogram bars are the query's buckets", () => {
    expect(describeShown({ ...dist, scheme }, "1m", "histogram")).toContain(`bars are the query's buckets (${desc})`);
  });
  it("words the CCDF as at or above on lower-inclusive buckets", () => {
    expect(describeShown({ ...dist, scheme }, "1m", "histogram", "ccdf")).toMatch(/^Share of observations at or above each value, P\(X ≥ x\)/);
  });
  it("tells the reader the CCDF marks 1/n so a flat tail below it is not read as zero", () => {
    for (const sch of [scheme, classic]) {
      expect(describeShown({ ...dist, scheme: sch }, "1m", "histogram", "ccdf")).toContain("marks 1/n, the smallest resolvable share");
    }
  });
  it("words the Q-Q plot as first range against second with a y = x reference", () => {
    expect(describeShown({ ...dist, scheme }, "1m", "histogram", "qq")).toMatch(/^Q-Q plot: .*y = x/);
  });
  it("keeps the Prometheus wording for source buckets", () => {
    expect(describeShown({ ...dist, scheme: classic }, "1m", "heatmap")).toContain("from increase() of the histogram; bins are the source buckets");
    expect(describeShown({ ...dist, scheme: classic }, "1m", "histogram", "ccdf")).toMatch(/^Share of observations above each value/);
  });
  it("explains the Elasticsearch caveats in plain words", () => {
    expect(caveatText("zero_is_no_documents")).toContain("no traffic");
    expect(caveatText("approximate_percentile")).toContain("TDigest");
    expect(caveatText("query_chosen_buckets")).toContain("smaller interval");
  });
  it("words the percentile-band and quantile-curve marks as TDigest estimates over query-defined tiles for a linear scheme", () => {
    const percentiles = describeShown({ ...dist, scheme }, "1m", "heatmap", "percentiles");
    expect(percentiles).toContain("TDigest");
    expect(percentiles).not.toContain("source bucket");
    const curve = describeShown({ ...dist, scheme }, "1m", "histogram", "quantile_curve");
    expect(curve).toContain("TDigest");
    expect(curve).not.toContain("source-bucket boxes");
  });
  it("keeps the Prometheus bucket-edge wording for the percentile-band and quantile-curve marks on a classic scheme", () => {
    expect(describeShown({ ...dist, scheme: classic }, "1m", "heatmap", "percentiles")).toContain("the source bucket holding each percentile");
    expect(describeShown({ ...dist, scheme: classic }, "1m", "histogram", "quantile_curve")).toContain("source-bucket boxes");
  });
});

describe("shownWhat", () => {
  const scheme = { kind: "classic", edges: [0.1, 1], schema: null, per_decade: null, description: "classic le buckets: 0.1, 1" };
  it("is describeShown for a time panel (its mark, the effective step)", () => {
    const data = { kind: "time", effective_step_ms: 60_000, dataset: { representation: "bucket_agg", quantile: null } } as never;
    expect(shownWhat(data, "heatmap", "band")).toBe(describeShown({ representation: "bucket_agg", quantile: null }, "1m", "time", ""));
  });
  it("says a calendar panel's values are per 1mo bucket, not per 1440m", () => {
    const dataset = { representation: "bucket_agg", producer: { kind: "code", node: "inline" }, step_ms: 86_400_000, calendar_step: "1mo" };
    const data = { kind: "time", effective_step_ms: 86_400_000, dataset } as never;
    expect(shownWhat(data, "heatmap", "band")).toMatch(/^Values per 1mo bucket as output by code node inline/);
  });
  it("follows the heatmap view, not the panel's mark", () => {
    const dataset = { representation: "distribution", quantile: null, scheme };
    const data = { kind: "heatmap", mark: "heatmap", effective_step_ms: 60_000, dataset } as never;
    expect(shownWhat(data, "percentiles", "band")).toBe(describeShown(dataset as never, "1m", "heatmap", "percentiles"));
    expect(shownWhat(data, "heatmap", "band")).toBe(describeShown(dataset as never, "1m", "heatmap", ""));
  });
  it("words a fleet with two or more clusters as grouped", () => {
    const dataset = { representation: "bucket_agg", quantile: null };
    const data = { kind: "fleet", effective_step_ms: 60_000, dataset, clusters: [{}, {}] } as never;
    expect(shownWhat(data, "heatmap", "quantiles")).toBe(describeShown(dataset, "1m", "fleet", "", "quantiles", true));
  });
});

describe("shownWhatCompact (simple mode: only sentences ending in the bin-scheme list are one line)", () => {
  const d = (kind: string, mark?: string) => ({ kind, mark, effective_step_ms: 60_000, dataset: {} }) as never;
  it("heatmap: the heatmap view ends in the scheme, the percentile view carries the estimator and n rule", () => {
    expect(shownWhatCompact(d("heatmap", "heatmap"), "heatmap")).toBe(true);
    expect(shownWhatCompact(d("heatmap", "heatmap"), "percentiles")).toBe(false);
  });
  it("histogram: bar and ECDF marks end in the scheme, CCDF and quantile curve do not", () => {
    expect(shownWhatCompact(d("histogram", "histogram"), "heatmap")).toBe(true);
    expect(shownWhatCompact(d("histogram", "ecdf"), "heatmap")).toBe(true);
    expect(shownWhatCompact(d("histogram", "ccdf"), "heatmap")).toBe(false);
    expect(shownWhatCompact(d("histogram", "quantile_curve"), "heatmap")).toBe(false);
    expect(shownWhatCompact(d("histogram", "qq"), "heatmap")).toBe(false);
  });
  it("every other kind is in full", () => {
    expect(shownWhatCompact(d("time"), "heatmap")).toBe(false);
    expect(shownWhatCompact(d("spc"), "heatmap")).toBe(false);
  });
});

describe("caller-supplied samples (plot mode)", () => {
  const sampleBar = {
    kind: "bar", effective_step_ms: 0, order: "descending", series: [],
    dataset: { representation: "samples", source: "inline", start_ms: 0, end_ms: 0 },
  } as unknown as PanelData;
  it("says what the bars are and that Claude supplied them, with no time-series wording", () => {
    const text = shownWhat(sampleBar, "heatmap", "band");
    expect(text).toContain("zero baseline");
    expect(text).toContain("supplied by Claude");
    expect(text).not.toMatch(/bucket|envelope|step/);
    expect(isSuppliedSample(sampleBar)).toBe(true);
  });
  it("says ratio bars grow from x1 on a log axis, never from a zero baseline", () => {
    const text = shownWhat({ ...(sampleBar as object), scale: "ratio" } as unknown as PanelData, "heatmap", "band");
    expect(text).toContain("×1 (no change)");
    expect(text).toContain("log axis");
    expect(text).not.toContain("zero baseline");
    expect(text).toContain("supplied by Claude");
  });
  it("does not claim the y axis lacks a reference range", () => {
    const notes = panelNotes([], { yScaledToData: true, nMin: null, representation: "samples" });
    expect(notes.map((n) => n.key)).not.toContain("y_scaled_to_data");
  });
  it("names inline line data as supplied by Claude, not as a code node", () => {
    const d = { source: "inline", producer: { kind: "code" as const, node: "inline", output: "plot" }, parents: [] };
    expect(provenanceText(d)).toBe("data supplied by Claude");
    expect(provenanceParts(d)).toBeNull();
  });
});

describe("unitUnchecked (t2e5.9)", () => {
  const y = (unit: string | null, unit_provenance: string | null) => ({ y: { range_mode: "data" as const, unit, label: null, unit_provenance } });
  it("says an asserted unit is unchecked when there is no catalog", () => {
    expect(unitUnchecked(y("ms", "provided by claude"), false)).toBe("ms: unit supplied by caller, unchecked (no catalog)");
  });
  it("keeps the daemon's word that nothing checked it", () => {
    expect(unitUnchecked(y("ms", "provided by claude; unit supplied by caller, unchecked: no catalog"), true)).toBe(
      "ms: unit supplied by caller, unchecked",
    );
  });
  it("is silent for a checked, inferred or absent unit", () => {
    expect(unitUnchecked(y("ms", "provided by claude; agrees with ms (catalog)"), true)).toBeNull();
    expect(unitUnchecked(y("s", "suffix _seconds"), false)).toBeNull();
    expect(unitUnchecked(y(null, null), false)).toBeNull();
  });
});
