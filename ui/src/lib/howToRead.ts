// How to read each chart (bead ko3e): the texts behind a panel's ? button, keyed by panel kind and
// the view it is showing now. One place for every chart type, so a new kind or view without a text
// fails howToRead.test.ts (and svelte-check, through HOW_TO_READ_KEYS' mapped type).
//
// Each text says what the axes are, how to read one point, what normal looks like and what to look
// for, in the glossary's words (docs/glossary.md); a statistics term gets a one-line gloss. They
// describe what the plot components draw: change a text when you change its chart.
import type { PanelData } from "./api";
import { DIST_VIEWS, type DistView } from "./distTitle";
import { FLEET_VIEWS, HEAT_VIEWS, isSuppliedSample, type FleetView, type HeatView } from "./panelNotes";
import { LITTLES_VIEWS, type LittlesView } from "../chart/littles";
import { SEASONAL_VIEWS, type SeasonalView } from "../chart/seasonal";

export interface ReadText { title: string; text: string }

/** Every key a panel kind can show, by kind: the main text of each view it has. */
export const HOW_TO_READ_KEYS = {
  time: ["time", "time.quantile", "time.indexed", "time.filtered"],
  heatmap: HEAT_VIEWS.map((v) => `heatmap.${v}`),
  histogram: DIST_VIEWS.map((v) => `histogram.${v}`),
  fleet: FLEET_VIEWS.map((v) => `fleet.${v}`),
  spc: ["spc.individuals", "spc.counts", "spc.insufficient"],
  littles: LITTLES_VIEWS.map((v) => `littles.${v}`),
  seasonal: SEASONAL_VIEWS.map((v) => `seasonal.${v}`),
  spectrum: ["spectrum"],
  spectrogram: ["spectrogram"],
  bar: ["bar.linear", "bar.ratio"],
  sample_histogram: ["sample_histogram"],
  sample_heatmap: ["sample_heatmap"],
} satisfies { [K in PanelData["kind"]]: readonly string[] };

/** Short notes for what is layered on a time-axis chart, added after its main text when drawn. */
export const LAYER_KEYS = ["layer.others", "layer.normal", "layer.ghost", "layer.lines", "layer.rug", "layer.marginal", "layer.annotations"] as const;
export type LayerKey = (typeof LAYER_KEYS)[number];

/** Panel groups, by binding kind (lib/groups.ts KIND_LABELS); `group` is the fallback. */
export const GROUP_KEYS = ["group.RED", "group.USE", "group.littles_law", "group.metric_set", "group"] as const;

export const HOW_TO_READ: Record<string, ReadText> = {
  // ---- time panels ----
  time: {
    title: "Time series",
    text: "Time runs left to right and the y axis is the value, in the panel's unit. Each line is a series, one stepped segment per display bucket at that bucket's average; the shaded band behind it spans the bucket's min to max (the envelope), so a short spike stays visible even when buckets are merged. Normal is a line within its usual range with a narrow band: look for steps, trends, spikes only the band shows, and series that part ways. A break in a line is missing data, never zero; a sparse series is drawn as dots, one per sample.",
  },
  "time.quantile": {
    title: "Percentile over time",
    text: "Time runs left to right; each line is a percentile computed by the source at each query step (p99: the value 99% of observations stayed at or below). There is no min–max band: percentiles cannot be merged, so every point is the source's own estimate for its bucket. Faint dashed stretches are buckets with too few observations for that percentile to mean anything. Look for one percentile rising while the others stay flat (a tail problem), or all of them moving together (everything got slower).",
  },
  "time.indexed": {
    title: "Indexed view",
    text: "Each series is divided by its baseline (its own mean over the time range, the previous time range, or last week, as the badge says), so the y axis is a ratio on a log scale centred on ×1. ×1 means the same as the baseline, and ×2 and ×0.5 sit equally far from it, so a rise and a drop of the same factor look alike. Series of different sizes or units become comparable: look for the one that left ×1 first or went furthest.",
  },
  "time.filtered": {
    title: "Filtered view",
    text: "A filter (low-, high- or band-pass) separates the slow part of the series from the fast part. The view switch picks what is drawn: the filtered line over the faint raw series, the filtered line alone, the raw series with the removed part dashed, or the raw series. Dashed stretches of the filtered line near the start, the end or a gap are filter edges, where the filter saw too little data: don't trust them. A low-pass line is the trend under the noise; a high-pass removed part is the slow drift taken out.",
  },
  "layer.others": {
    title: "Others",
    text: "The dashed grey line with a band pools the series not drawn on their own: their median, with a min–max band.",
  },
  "layer.normal": {
    title: "Normal band",
    text: "The faint band in a series' colour is its normal band: the usual range for this hour of the week, from the operating profile. A line outside it is unusual for this time, not just high or low.",
  },
  "layer.ghost": {
    title: "Last week",
    text: "The faint dashed line (the ghost) is the same time range one week earlier: compare shape and level against it.",
  },
  "layer.lines": {
    title: "Context lines",
    text: "Horizontal lines are context: a hard limit long-dashed in vermilion, thresholds short-dashed in the colour of their tone, references dotted grey. Hover their chip for who set each one and why.",
  },
  "layer.rug": {
    title: "Coverage rug",
    text: "The strip under the chart marks buckets that were not fully observed: grey fill for partial, solid grey for empty (no samples), hatched for unknown (the source could not tell), a dotted line before a series starts. Hover a cell for why.",
  },
  "layer.marginal": {
    title: "Side histogram",
    text: "The histogram at the right shares the chart's y axis: filled, the distribution of the values over the time range; outlined, the reference it is compared with (named in its header). Arrows at its ends give the share beyond the chart's y range.",
  },
  "layer.annotations": {
    title: "Annotations",
    text: "Dashed vertical lines are events, shaded spans regions, horizontal lines and bands thresholds and value bands, coloured by who made them (Claude or you).",
  },

  // ---- distributions over time ----
  "heatmap.heatmap": {
    title: "Histogram heatmap",
    text: "Time runs left to right and the y axis is the value (log-spaced when values span two decades or more); each cell is one display bucket by one value bucket, coloured by how many observations fell in it, or by its share of the column with the colour switch. Counts are coloured on a log(1+count) scale, so rare values stay visible but colour is not proportional to count. A steady bright ridge is normal: look for a second ridge (a separate slow mode), a ridge drifting up, or a smear upward (a fattening tail). Hatched columns are unknown (no data), dot-textured ones a live series with no samples, and dimmed cells have too few observations to judge.",
  },
  "heatmap.percentiles": {
    title: "Percentile bands",
    text: "Time runs left to right on a log value axis; each band is one percentile (p99: 99% of the column's observations were at or below it), drawn as the value bucket that holds it, because a histogram only knows a percentile to within a bucket. A band is drawn only where the column has enough observations for it (n ≥ 10/(1−q), so 1000 for p99); a faded mark in its lane at the bottom means too few. The strip below counts observations per column: a jump over a thin column rests on little traffic. Look for the upper bands lifting while p50 stays put (a tail problem).",
  },

  // ---- distribution panels (one time range or a few) ----
  "histogram.histogram": {
    title: "Histogram",
    text: "The x axis is the value (log-spaced when values span two decades or more) and each bar is one value bucket of the source histogram; its height is the count in that bucket, or its share, or its share per decade with the switches. With several time ranges each has its own outline colour, and the default is share per decade because their totals differ. Look for the peak (the typical value), a long right tail or a second hump (a slower group), and where the outlines differ. Drag on the plot to read the share below, inside the bucket and above a threshold.",
  },
  "histogram.ecdf": {
    title: "ECDF",
    text: "ECDF means empirical cumulative distribution: for each value on the x axis, the share of observations at or below it, rising from 0% to 100%. Dots at bucket edges are exact; between edges the curve is only known to lie inside the shaded box, because the source counts whole buckets. Read the median where a curve crosses 50%; a curve further right means larger values. The legend's max |ΔF| is the largest vertical gap between two time ranges' curves where both are exact.",
  },
  "histogram.quantile_curve": {
    title: "Quantile curve",
    text: "The x axis is the quantile q (by default in nines: p50, p90, p99, p99.9 equally spaced, so the tail gets room) and the y axis the value; each box is the value bucket that holds those quantiles. Read across: at p99 the box is the range 99% of observations stayed at or below. A curve that turns sharply up at the right is a heavy tail; a time range whose boxes sit higher at the right has a worse tail even when its median matches. The dashed vertical line is the highest quantile its n supports (n ≥ 10/(1−q)); boxes past it are faded.",
  },
  "histogram.ccdf": {
    title: "CCDF",
    text: "CCDF means complementary cumulative distribution: for each value x (log axis), the share of observations above x, on a log y axis from 1 (all of them) down to 1/n. Read one point as \"1e-2 at 2 s: 1% took longer than 2 s\". A curve that drops fast is a light tail; one that stays high to the right is a heavy tail, and a time range whose curve sits right of or above another's has the slower tail. Dots at bucket edges are exact, the boxes between them the bucket's uncertainty, and below the dotted 1/n line there is too little data to say. Hover to read P(X > x); click to pin it.",
  },
  "histogram.qq": {
    title: "Q-Q plot",
    text: "Q-Q means quantile–quantile: each box pairs the same quantile of two time ranges, the first on x and the second on y, both in the value's unit. On the dashed y = x line the two have equal quantiles, so boxes along it mean the same distribution. Boxes above the line mean the second time range is larger there: bending up at the right means its tail is heavier, a parallel offset means everything shifted. Each box spans the value buckets that hold the quantile; faded boxes are tail quantiles too few observations support.",
  },

  // ---- fleets (many members of one group) ----
  "fleet.band": {
    title: "Fleet band (SPC)",
    text: "One group of members (pods, instances) over time: the line is the members' median and the two shaded zones are ±2σ and ±3σ around it, where σ (sigma) is a robust spread from the median absolute deviation, pooled over ±6 steps: the reference the outlier tests use. Members are not drawn one by one; only outliers are, coloured and labelled: a member consistently off, shifted or drifting as a whole line, a transient as a grey line with its episodes coloured and bracketed on the time axis. A calm band with few outliers is normal; points beyond 3σ that no test flagged are expected noise (0.27% of points in a normal fleet). ▾ marks a step where the fleet widened faster than σ tracks, and hatched spans are data unknown.",
  },
  "fleet.quantiles": {
    title: "Fleet spread (quantiles)",
    text: "The members' values at each step as nested bands: min–max (lightest), 10–90% and 25–75% of the members, with the median line on top. These describe the fleet at that step and test nothing; the outliers drawn are the same as in the SPC view. A narrow, steady band is normal: look for the band widening (members diverging) or the median moving with it (the whole fleet changed). Lighter cells beyond a band are missing-member bounds: where alive members did not report, that quantile could lie anywhere in them.",
  },
  "fleet.heat": {
    title: "Member × time",
    text: "One row per member, time left to right; the colour is how far that member is from the fleet median at that step, in robust σ (orange above, purple below, neutral near 0, capped at the colour bar's ends). Rows are sorted with high outliers on top and low ones at the bottom, and each pixel column shows its most extreme step. A pale field is normal: look for a row that stays coloured (one member off), a vertical stripe (a moment that hit many members) or a row that changes colour at one time. Dots mean silent while alive; blank means no samples yet, or none since the last.",
  },
  "fleet.cloud": {
    title: "Fleet density cloud",
    text: "Time runs left to right and the value up; the shade of a cell is the share of the members alive at that step whose value falls in that range, and the line is the median. A column's shades add up to the share that reported, so silent members thin it instead of vanishing. One dense, steady streak is normal: look for a second streak (a subgroup behaving differently), the cloud spreading, or columns going faint. The strip at the bottom is the group's coverage: grey where members were silent, hatched where data is unknown.",
  },
  "fleet.multiples": {
    title: "Outlier small multiples",
    text: "One small chart per drawn outlier, all on the same time and value axes, so heights compare across them. Each shows the fleet's band and median for context and that one member in its colour. Read each as when and how the member left the fleet: a whole line off the band is a level or drift outlier, a short coloured burst a transient episode.",
  },

  // ---- checks ----
  "spc.individuals": {
    title: "Control chart (SPC)",
    text: "SPC means statistical process control. The blue line is the series, the dashed line its centre (the baseline's level) and the grey band the control limits at centre ± 3σ, σ being the baseline's typical variation; the shaded \"baseline\" span is where they were learned (a baseline from another time range is not drawn). Inside the band with no marks is in control: that wandering is common cause, ordinary noise. Filled vermilion dots are special causes a deciding rule flagged (beyond 3σ, or EWMA / CUSUM: tests for a small sustained shift); hollow dots are weaker run-rule hints. Hover a dot for the rule; the darker bands along each limit and the centre are their 99% uncertainty.",
  },
  "spc.counts": {
    title: "Count chart",
    text: "For event counts that are mostly zero a ±3σ band makes no sense, so this chart draws events per step against the baseline rate (dashed) and an exact upper limit for each judged step. The solid limit allows events to come in clusters (the cautious model the label rests on); the dotted one assumes independent events (Poisson). Steps under the limits are ordinary; a filled dot above the solid limit is a special cause, and a hollow dot above only the dotted one is undetermined. The legend's p values are the chance of this many events if nothing changed, under each model. A counter that did not exist before the range (absent from its history while a sibling series reported) can read \"new events\": none in the history, so they began after it, at or before the first event; the chart does not date the onset within the range.",
  },
  "spc.insufficient": {
    title: "Control chart without limits",
    text: "There was too little baseline data to set control limits, so the series is drawn alone and no point is judged; the caption says what was missing.",
  },
  "littles.verdict": {
    title: "Little's law check",
    text: "Little's law: in a steady system the requests in flight (L) equal the arrival rate (λ) times the time each spends (W). The top strip is L ÷ λW per Little's law window on a log axis: 1 (dashed) means the law holds, the dark band around the line is the measurement interval and the light band the common-cause envelope, the variation expected from small numbers. The chart below draws L (solid) and λ·W (dashed) in requests in flight. Shaded windows broke the law beyond both bands: solid is a special cause worth investigating, hatched common cause (don't chase it), and a bar on top marks a load peak that left steady state. A dotted pink line is a systematic offset, usually the metrics not measuring the same requests.",
  },
  "littles.raw": {
    title: "Little's law raw view",
    text: "The inputs at their own sub-step, unjudged, on one time axis: arrivals per second (λ), latency in seconds (W), and the observed concurrency L (solid) against the calculated λ·W (dashed, one value per Little's law window). This view tests nothing; it is for checking by eye that the inputs look sane. Where the two concurrency lines track each other the law holds; a gap that opens at a load peak and closes after is the system leaving steady state, a constant gap a measurement mismatch.",
  },
  "seasonal.overlay": {
    title: "Seasonal comparison",
    text: "The x axis is time within one cycle (a day, a week, or the preceding windows, as the caption says). The bold blue line is now; the faint lines are earlier cycles, the dashed line their median and the grey band the 90% range of how ordinary cycles differ from it (the common-cause envelope). Now inside the band is usual for this time of day or week; vermilion dots are points flagged outside it. Cycles left out (an incident, missing data) are listed in the caption.",
  },
  "seasonal.ratio": {
    title: "Seasonal ratio",
    text: "Now divided by the reference (the median of earlier cycles) at each point of the cycle, on a log axis where 1 means as usual; a difference view shows now minus the reference instead, where 0 means as usual. The grey band is the 90% range ordinary cycles show, in the same units. Inside the band is normal; a stretch above or below it says how much more or less than usual, with the daily or weekly shape taken out.",
  },

  // ---- periodicity ----
  spectrum: {
    title: "Periodogram",
    text: "A periodogram finds repeating patterns: the x axis is the period (log scale) and the y axis the share of the series' variance a cycle of that period explains, from 0 to 1. A peak means the series repeats at that period; significant peaks are labelled, with a bar over the peak for the period's uncertainty. Significant means above both the dashed line (1% false-alarm level against white noise, independent scatter) and the dotted one (against red noise, where each point follows the one before). Hatched zones are periods this query cannot see: shorter than 2 query steps, or longer than half the time range. No labelled peak means no regular cycle.",
  },
  spectrogram: {
    title: "Spectrogram",
    text: "A spectrogram is a periodogram per time window: time runs left to right (a column per window), the period up the y axis on a log scale (long periods at the top), and the colour is the share of that window's variance a cycle of that period explains (linear, 0 to 1). A bright horizontal streak is a cycle that persists; one that appears, fades or slides up or down shows when a periodic behaviour started, stopped or changed its period. Faint cells are below the 1% false-alarm level (not significant), and hatched columns are windows less than half covered by data.",
  },

  // ---- supplied data (plot mode) ----
  "bar.linear": {
    title: "Bar chart",
    text: "One bar per label, its length the value from a zero baseline that is never cut, so lengths compare directly. Bars are sorted largest first unless the order was given; with several series, a label's bars sit side by side on one shared axis. A whisker is the interval supplied with the value: two bars whose whiskers overlap may not really differ. A missing value is said, never drawn as zero.",
  },
  "bar.ratio": {
    title: "Ratio bars",
    text: "Each bar is a ratio (such as now ÷ baseline), drawn up or down from ×1, the no-change line, on a log axis so ×2 and ×0.5 are equal changes. Bars up are higher than the baseline and bars down lower; the length says how many times. A whisker is the supplied interval: one that crosses ×1 is consistent with no change.",
  },
  sample_histogram: {
    title: "Histogram of supplied values",
    text: "One histogram per supplied column, over shared bins: the x axis is the value (linear, the outer bin edges at the ends) and a bar's height is the count in that bin. Every column uses the same height scale, so equal heights mean equal counts; the columns' totals can differ, so compare shapes with that in mind. Hover a bar for its bin and count.",
  },
  sample_heatmap: {
    title: "Matrix heatmap",
    text: "A table of supplied values, one cell per row and column, coloured on a linear scale from the smallest value (dark) to the largest (light), as the colour bar shows. Look for rows or columns that stand out and blocks of similar colour. A blank cell is a missing value, not zero; hover a cell for its value.",
  },

  // ---- panel groups ----
  "group.RED": {
    title: "RED view",
    text: "A service's Rate (requests per second), Errors and Duration (latency) stacked on one time axis, so a change in one reads against the others at the same moment. Hover or drag on any panel to see that time on all of them. Each role's badge says whether it changed against the reference time range, and from when; a dashed card is a role with no signal, with what to instrument.",
  },
  "group.USE": {
    title: "USE view",
    text: "A resource's Utilization (share of capacity in use), Saturation (work waiting) and Errors stacked on one time axis. Hover or drag on any panel to see that time on all of them. Saturation rising while utilization is high is the resource running out; each badge says whether a role changed against the reference time range, and a dashed card is a role with no signal.",
  },
  "group.littles_law": {
    title: "Little's law view",
    text: "Arrival rate (λ), latency (W) and concurrency (L) stacked on one time axis, with the check of L against λ·W below them. Hover or drag on any panel to see that time on all of them. Read the check first: where L and λ·W part ways, the role panels above show which input moved.",
  },
  "group.metric_set": {
    title: "Metric set",
    text: "Related metrics stacked on one time axis, so a change in one reads against the others at the same moment. Hover or drag on any panel to see that time on all of them; each badge says whether a metric changed against the reference time range.",
  },
  group: {
    title: "Panel group",
    text: "Related panels stacked on one time axis: hover or drag on any of them to see that time on all. A dashed card is a role with no signal.",
  },
};

/** What a panel is showing right now: its local view switches and the layers it drew. */
export interface PanelViews {
  heat: HeatView; dist: DistView; fleet: FleetView;
  /** each Little's law / seasonal facet's own view (facets switch independently) */
  littles: readonly LittlesView[]; seasonal: readonly SeasonalView[];
  indexed: boolean; filtered: boolean; marginal: boolean; annotations: boolean;
}

const uniq = <T>(xs: readonly T[]): T[] => [...new Set(xs)];

/** The keys of the texts for `data` on its current views: the main text(s) first, then layer notes. */
export function howToReadKeys(data: PanelData, v: PanelViews): string[] {
  const ann = v.annotations ? ["layer.annotations"] : [];
  switch (data.kind) {
    case "time": {
      const ov = data.overlays;
      return [
        data.dataset.representation === "quantile" ? "time.quantile" : "time",
        ...(v.indexed ? ["time.indexed"] : []),
        ...(v.filtered ? ["time.filtered"] : []),
        ...(data.series.some((s) => s.summary) ? ["layer.others"] : []),
        ...(ov?.flags?.normal && ov.normal.available && ov.normal.series ? ["layer.normal"] : []),
        ...(ov?.flags?.ghost && ov.ghost.loaded && ov.ghost.series?.length ? ["layer.ghost"] : []),
        ...(ov?.flags?.limit && ov.limit.available && ov.limit.lines?.length ? ["layer.lines"] : []),
        ...((data.bucket_state?.length ?? 0) > 0 ? ["layer.rug"] : []),
        ...(v.marginal ? ["layer.marginal"] : []),
        ...ann,
      ];
    }
    case "heatmap": return [`heatmap.${v.heat}`];
    case "histogram": return [`histogram.${v.dist}`];
    case "fleet": return [`fleet.${v.fleet}`, ...ann];
    case "spc": {
      const modes = uniq(data.series.map((s) => (s.mode === "counts" && s.counts ? "spc.counts" : s.mode === "counts" || s.mode === "insufficient_data" ? "spc.insufficient" : "spc.individuals")));
      const order = HOW_TO_READ_KEYS.spc as readonly string[];
      return [...(modes.length ? modes.sort((a, b) => order.indexOf(a) - order.indexOf(b)) : ["spc.individuals"]), ...ann];
    }
    case "littles": return [...uniq(v.littles.length ? v.littles : ["verdict"]).map((x) => `littles.${x}`), ...ann];
    case "seasonal": return [...uniq(v.seasonal.length ? v.seasonal : ["overlay"]).map((x) => `seasonal.${x}`), ...ann];
    case "spectrum": return ["spectrum"];
    case "spectrogram": return ["spectrogram", ...ann];
    case "bar": return [`bar.${data.scale === "ratio" ? "ratio" : "linear"}`];
    case "sample_histogram": return ["sample_histogram"];
    case "sample_heatmap": return ["sample_heatmap"];
    default: {
      const none: never = data;
      return none;
    }
  }
}

/** Supplied columns (plot mode) are compared as columns, not time ranges. */
const supplied = (t: ReadText): ReadText => ({ ...t, text: t.text.replaceAll("time ranges", "columns").replaceAll("time range", "column") });

/** The texts for `data` on its current views, in the order the popover shows them. */
export function howToRead(data: PanelData, v: PanelViews): (ReadText & { key: string })[] {
  const sample = data.kind === "histogram" && isSuppliedSample(data);
  return howToReadKeys(data, v).flatMap((key) => {
    const t = HOW_TO_READ[key];
    if (!t) return [];
    return [{ key, ...(sample ? supplied(t) : t) }];
  });
}

/** The text for a panel group of binding kind `kind`. */
export function groupHowToRead(kind: string): ReadText & { key: string } {
  const key = `group.${kind}`;
  return HOW_TO_READ[key] ? { key, ...HOW_TO_READ[key] } : { key: "group", ...HOW_TO_READ.group };
}
