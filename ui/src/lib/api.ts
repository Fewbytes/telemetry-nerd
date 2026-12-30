import type { FleetData } from "../chart/fleet";
import type { SeasonalSeries } from "../chart/seasonal";
import type { SpcBaseline, SpcSeries } from "../chart/spc";
import type { BarInput, BarOrder, BarScale } from "../chart/bar";
import type { LittlesSeries, LittlesUnmatched } from "../chart/littles";
import type { VariationSource } from "./sources";
export interface ChartSpec {
  layers: {
    mark: string; data: string;
    windows?: { start_ms: number; end_ms: number; label: string }[]; color?: "count" | "density";
    quantiles?: number[];
  }[];
  y: {
    range_mode: "data" | "reference" | "semantic"; unit: string | null; label: string | null;
    /** who vouched for `unit` and how far it was checked ("provided by claude; ...") */
    unit_provenance?: string | null;
    views?: YView[]; selected?: YView | null; context?: YContext | null;
  };
  overlays?: OverlayFlags;
  auto?: { transform: "rate" | "reframe" | "rescope"; source_dataset: string; reason: string } | null;
  signal?: { filter: string; kind: string; reason: string; offered: string[]; default: string; selected?: string | null } | null;
  references?: Record<string, { mode: string; label: string; start_ms: number; end_ms: number; shift_ms: number; series: string; dist?: string | null }>;
  marginal?: { reference: "previous" | "week" | "profile"; author?: string; reason?: string | null } | null;
  /** the panel is one role of a panel group (bead czt.3) */
  group?: { id: string; role: string } | null;
  /** the user's marker size for this panel (null/absent = automatic) */
  point_size?: "S" | "M" | "L" | "XL" | null;
  /** distribution panel: the question each view (histogram, ecdf, ...) was drawn to answer */
  view_questions?: Record<string, string>;
}
/** What the catalog says about the y axis (bead 2as.10). */
/** A line drawn from catalog context (2as.15): a hard limit, a threshold or a reference series. */
export interface ContextLine {
  metric: string; dataset?: string | null; hi: number; basis: string;
  kind?: "limit" | "threshold" | "reference"; label?: string | null; origin?: string | null;
  confidence?: number | null; tone?: "bad" | "warn" | "info" | null; value?: number | null;
}
/** A proposed way to show the metric that carries its own context; accepting makes a new panel. */
export interface Reframing { title: string; reason: string; basis: string; expr: string; kind: "substitute" | "percent_of_limit"; unit?: string | null }
export interface YContext {
  natural_lo: number | null; natural_hi: number | null; bounds: string | null; bounds_origin: string | null;
  bounds_basis?: string | null; bounds_confidence?: number | null; // why a derived/asserted bound holds
  limit: ContextLine | null;
  lines?: ContextLine[];
  reframes?: Reframing[];
  profile: { lo: number; hi: number; label: string } | null;
  /** observed characteristic range from a catalog scan (4f1): descriptive, never a bound */
  typical?: { lo: number; hi: number; label: string; basis: string } | null;
  notes: string[];
}
export interface YView {
  mode: "auto" | "zero" | "data" | "reference" | "semantic" | "meaningful" | "band" | "log" | "indexed" | "typical";
  baseline?: "window" | "previous" | "week" | null;
  label: string; reason?: string | null; lo?: number | null; hi?: number | null;
  id?: string | null; author?: string | null;
}
export interface Panel {
  id: string; question: string; status: string; spec: ChartSpec;
  datasets: string[]; created_at_ms: number;
  answered_by: string | null; closed: boolean;
}
export interface SeriesData {
  id: string; labels: Record<string, string>; ts: number[];
  avg: (number | null)[]; min: (number | null)[]; max: (number | null)[]; count: (number | null)[];
  /** declared interval of a code output (DatasetMeta.uncertainty says what it is) */
  lo?: (number | null)[]; hi?: (number | null)[];
  /** over the line budget (14y): this row summarises the series not drawn as lines */
  summary?: OthersSummary;
  /** summary rows: how many of the summarised series reported at each step */
  reporting?: number[];
}
export interface OthersSummary {
  kind: "others"; members: number; names: string[]; more: number; line: "median"; band: "min-max";
}
/** A tier-2 code output's producer (spec §5.2): the code node and its output name. */
export interface Producer { kind: "code" | "binding"; node?: string; output?: string; op?: string; description?: string }
/** Declared uncertainty: an interval (lo/hi per row) of `level` by `method`, or exact. */
export interface Uncertainty { method?: string; level?: number | null; kind?: string; exact?: boolean }
export interface DatasetMeta {
  id: string; source: string; expr: string; start_ms: number; end_ms: number;
  step_ms: number; resolution_ms: number; representation: string;
  quantile?: number | null; n_min?: number | null;
  scheme?: BucketSchemeInfo | null; histogram?: { selector: string; by: string[] } | null;
  source_caveats?: string[];
  /** "1mo" | "1q" | "1y" when the buckets follow that calendar cadence: `step_ms` then only widens each point */
  calendar_step?: string | null;
  producer?: Producer | null; parents?: string[]; unit?: string | null; uncertainty?: Uncertainty | null;
  /** the language `expr` is written in ("promql" or "es_dsl"); distinguishes TDigest percentiles from Prometheus ones */
  query_language?: string | null;
}
/** Distribution cells. lo === null means -Inf, hi === null means +Inf (JSON has no Infinity). */
export interface FilterInfo {
  filter: string; kind: "lowpass" | "highpass" | "bandpass"; reason: string;
  offered: ("overlay" | "filtered" | "removed" | "raw")[]; default: "overlay" | "filtered" | "removed" | "raw";
  selected?: "overlay" | "filtered" | "removed" | "raw" | null;
  edges: Record<string, number[][]>; period_ms: number; period_hi_ms?: number | null;
}
export interface SpectrumPanelData extends PanelDataBase {
  kind: "spectrum"; effective_step_ms: number; limits: { shortest_s: number; longest_s: number };
  series: { id: string; labels: Record<string, string>; periods_s: number[]; power: number[]; level: number;
    red_level?: number[]; ar1_phi?: number;
    peaks: { period_s: number; interval_s: [number, number]; power: number; significant: boolean; fap: number; fap_red_noise?: number; period: string }[]; caveats: string[] }[];
}
export interface SpectrogramPanelData extends PanelDataBase {
  kind: "spectrogram"; segment_ms: number; hop_ms: number; overlap: number; effective_step_ms: number;
  limits: { shortest_s: number; longest_s: number };
  series: { id: string; labels: Record<string, string>; ts: number[]; rows: { lo_s: number[]; hi_s: number[] };
    power: ((number | null)[])[]; level: (number | null)[] }[];
}
export interface SeasonalPanelData extends PanelDataBase {
  kind: "seasonal"; effective_step_ms: number; tz: string; series: SeasonalSeries[];
}
export interface FleetPanelData extends PanelDataBase, FleetData {
  kind: "fleet"; effective_step_ms: number;
}
export interface SpcPanelData extends PanelDataBase {
  kind: "spc"; effective_step_ms: number; baseline: SpcBaseline; series: SpcSeries[];
  skipped: { labels: Record<string, string>; reason: string }[];
}
export interface LittlesPanelData extends PanelDataBase {
  kind: "littles"; effective_step_ms: number; window_ms: number; substep_ms: number;
  series: LittlesSeries[]; unmatched: LittlesUnmatched[]; more_groups: number;
}
export interface BarPanelData extends PanelDataBase {
  kind: "bar"; effective_step_ms: number; order: BarOrder; series: { label: string; rows: BarInput[] }[];
  /** "ratio": the caller declared the values ratios (log axis centred on 1); absent on older panels */
  scale?: BarScale;
}
export interface IndexPayload {
  baseline: "window" | "previous" | "week"; label: string; refused?: string;
  values?: Record<string, number | null>;
  series?: { id: string; ts: number[]; avg: (number | null)[]; count: (number | null)[] }[];
}
export interface MarginalData {
  basis: "distribution" | "samples"; what: string; n_min: number; windows: WindowHist[]; excluded: number[];
  reference: { mode: string; label: string; start_ms: number; end_ms: number }; author: string; reason: string | null;
}
export interface HeatCells { ts: number[]; lo: (number | null)[]; hi: (number | null)[]; c: number[] }
/** Per column, the source bucket holding a quantile (server-side, n-gated). */
export interface QuantileBand { ts: number[]; lo: (number | null)[]; hi: (number | null)[] }
export interface HeatSeries {
  id: string; labels: Record<string, string>;
  ts: number[]; n: number[]; cover: number[]; cells: HeatCells;
  state?: BucketStatePayload | null;
  quantiles?: Record<string, QuantileBand>; // key String(q); band only where n >= minSamples(q)
}
export interface WindowHist {
  label: string; start_ms: number; end_ms: number; n: number; columns: number;
  /** caller-supplied sample (plot_data): no time range, `missing` values were null and dropped */
  missing?: number;
  expected_columns?: number; unknown?: boolean; unknown_columns?: number; missing_columns?: number;
  lo: (number | null)[]; hi: (number | null)[]; c: number[];
  /** source buckets, only present when `lo/hi/c` were value-merged into bars */
  source?: { lo: (number | null)[]; hi: (number | null)[]; c: number[] };
}
export interface BucketSchemeInfo {
  kind: string; edges: number[]; schema: number | null; per_decade: number | null;
  /** linear (Elasticsearch): bucket width and offset chosen by the query */
  width?: number | null; offset?: number | null;
  description: string;
}
export interface BucketStatePayload { id: string; ts: number[]; state: number[]; observed: number[]; expected: number[]; flags: number[] }
export interface Where { spans?: [number, number][] | null; series?: string[] | null }
export interface Caveat { code: string; severity: "info" | "warn" | "blocks_claim"; message: string; where?: Where | null; source: string }
/** `compute`: the compute features (model output) served on this payload, beside the render
 *  core (t2e5.7): marginal, filter, normal, analysis. Each is there only because a caller opted in. */
interface PanelDataBase { panel: Panel; dataset: DatasetMeta; caveats: string[]; located?: Caveat[]; compute?: string[] }
/** Reference layers on a time panel (bead 2as.11): availability always, data only when on. */
export interface LineData extends ContextLine { series?: SeriesData[] }
export interface OverlayFlags { normal: boolean; limit: boolean; ghost: boolean }
export interface BandSeries { ts: number[]; lo: (number | null)[]; hi: (number | null)[] }
export interface GhostSeries { id: string; ts: number[]; avg: (number | null)[]; count: (number | null)[] }
export interface OverlaysPayload {
  flags: OverlayFlags;
  normal: { available: boolean; reason?: string; label?: string; stale?: boolean; series?: Record<string, BandSeries>; unmatched?: string[] };
  limit: { available: boolean; reason?: string; label?: string; metric?: string; hi?: number; lines?: LineData[] };
  ghost: { available: boolean; reason?: string; loaded: boolean; label?: string; series?: GhostSeries[] };
}
export interface TimePanelData extends PanelDataBase { kind: "time"; bucket_state?: BucketStatePayload[]; bucket_state_more?: number; overlays?: OverlaysPayload; effective_step_ms: number; series: SeriesData[]; marginal?: MarginalData | null; index?: IndexPayload | null; raw?: SeriesData[]; removed?: SeriesData[]; filter?: FilterInfo }
export interface HeatmapPanelData extends PanelDataBase {
  kind: "heatmap"; mark: "heatmap" | "percentiles"; effective_step_ms: number; value_merge: number; facet_height_px: number; series: HeatSeries[];
}
export interface HistogramPanelData extends PanelDataBase {
  kind: "histogram"; mark: "histogram" | "ecdf" | "quantile_curve" | "ccdf" | "qq"; effective_step_ms: number; value_merge: number;
  series: { id: string; labels: Record<string, string>; windows: WindowHist[] }[];
}
/** A caller-supplied sample (plot_data kind=histogram): `counts` per column over the shared `edges`. */
export interface SampleHistogramPanelData extends PanelDataBase {
  kind: "sample_histogram"; mark: "histogram"; effective_step_ms: number; edges: number[];
  series: { label: string; n: number; missing: number; counts: number[] }[]; bin_rule: string; text: string;
}
/** A caller-supplied matrix (plot_data kind=heatmap): `cells` is row-major, null = missing. */
export interface SampleHeatmapPanelData extends PanelDataBase {
  kind: "sample_heatmap"; effective_step_ms: number; row_labels: string[]; column_labels: string[]; cells: (number | null)[][];
  min: number; max: number; legend: string;
}
export type PanelData = TimePanelData | SampleHeatmapPanelData | SampleHistogramPanelData | HeatmapPanelData | HistogramPanelData | SpectrumPanelData | SpectrogramPanelData | SpcPanelData | SeasonalPanelData | FleetPanelData | LittlesPanelData | BarPanelData;
export interface WorkspaceEvent {
  seq: number; ts_ms: number; actor: "claude" | "user" | "system" | "code"; type: string;
  object_id: string | null; klass: "intentional" | "ambient" | "internal";
  payload: Record<string, unknown>;
  /** the workspace whose log it is in (seqs are per workspace) */
  workspace_id: string;
}
export interface WorkspaceCounts { panels: number; hypotheses: number; findings: number; open_threads: number }
/** "charts" is the one persistent page of ad-hoc graphs: panels only, no reasoning objects. */
export type WorkspaceKind = "investigation" | "charts";
export interface WorkspaceInfo {
  id: string; title: string; question: string | null;
  /** closed: read-only, kept, reopenable; only a closed one can be deleted */
  closed: boolean; kind: WorkspaceKind;
  created_at_ms: number; last_activity_ms: number; last_used_ms?: number; counts: WorkspaceCounts;
}

export interface TimeSpan { start_ms: number; end_ms: number }
export interface Scope {
  source: string; selector: string; time_range: TimeSpan; step: string;
  aggregation: string; baseline_range: TimeSpan | null;
}
export type EvidenceRef =
  | { kind: "panel"; panel: string }
  | { kind: "annotation"; annotation: string }
  /** an object of another workspace (design workspace-scoping §9); deleted_workspace: gone since */
  | { kind: "citation"; workspace_id: string; id: string; deleted_workspace?: string }
  | { kind: "claim"; source: string; metric: string; field: string; origins: string[]; note?: string | null }
  | {
      kind: "statistic"; dataset: string; name: string; value: number;
      interval: [number, number] | null; exact: boolean; method: string;
      params: Record<string, unknown>;
      /** spec §5.3: the value's uncertainty is not known (citable, flagged) */
      uncertainty_unknown?: boolean;
      /** spec §5.4: what the op attributed the variation to */
      source?: VariationSource | null;
    };
/** Server-derived uncertainty flag on one evidence item of a finding (spec §5.3). */
export interface EvidenceFlag {
  evidence: number;
  flag: "uncertainty_unknown" | "input_uncertainty_unknown" | "uncertainty_not_propagated";
  message: string;
}
/** Server verdict on a finding's claim against its evidence (bead qxp). */
export interface ScopeCheck {
  status: "covered" | "beyond_evidence" | "undetermined";
  named: string[]; not_covered: string[]; undetermined: string[]; message: string;
}
/** Where a finding's source of variation came from, when not as cited (spec §5.4). */
export interface SourceFlag {
  evidence: number;
  flag: "source_derived" | "source_undetermined" | "source_downgraded" | "source_unverified";
  source?: VariationSource | null;
  message: string;
}
export interface Annotation {
  id: string; kind: "event" | "region" | "threshold" | "band" | "note";
  panel: string | null; t_start_ms: number | null; t_end_ms: number | null;
  value: number | null; value_hi: number | null; label: string; links: string[];
  author: string; created_at_ms: number; deleted: boolean;
}
/** Where a hypothesis applies (qy7q): a selector over a range, or prose as given. */
export interface HypothesisScope {
  text?: string | null;
  source?: string | null; selector?: string | null;
  time_range?: { start_ms: number; end_ms: number } | null;
  step?: string | null; aggregation?: string | null;
}
export interface Hypothesis {
  id: string; statement: string; status: "proposed" | "supported" | "refuted" | "inconclusive";
  author: string; evidence_for: string[]; evidence_against: string[];
  alternatives_considered?: string | null;
  /** why it was refuted / left inconclusive, when stated (aiy) */
  status_reason?: string | null;
  /** put aside without a verdict (fygk): reversible, never a claim about its truth value */
  hidden: boolean;
  /** why it was hidden, when given; cleared on unhide */
  hidden_reason?: string | null;
  scope?: HypothesisScope | null;
  created_at_ms: number; updated_at_ms: number;
}
/** A finding's stance on one hypothesis (aiy): a finding may link several. */
export interface HypothesisLink { id: string; stance: "for" | "against" }
export interface Finding {
  id: string; claim: string; scope: Scope; evidence: EvidenceRef[]; caveats: string[];
  hypotheses: HypothesisLink[]; answers_panel: string | null;
  author: string; created_at_ms: number;
  verdict: "accepted" | "rejected" | "needs-more" | null; verdict_comment: string | null;
  evidence_flags?: EvidenceFlag[];
  scope_note?: string | null;
  scope_check?: ScopeCheck | null;
  source_flags?: SourceFlag[];
}
export interface Gap {
  id: string; missing_signal: string; needed_for: string;
  suggestion: { name: string; type: "counter" | "gauge" | "histogram" | "summary"; labels: string[] } | null;
  author: string; created_at_ms: number;
}
export interface Message {
  id: string; thread: string; author: string; text: string; created_at_ms: number;
  /** seq of the message's thread.message event; compared with Presence.delivered_up_to/undelivered */
  seq: number | null;
}
/** Control frame on /ws (no seq, never logged): who is connected and what was delivered. */
export interface SessionPresence {
  consumer: string; kind: string; status: "live" | "terminal" | "offline";
  mode: "hook" | "channel" | null; since_ms: number | null;
}
export interface Presence {
  kind: "presence"; status: "live" | "terminal" | "offline";
  mode: "hook" | "channel" | null; since_ms: number | null;
  /**
   * Delivery state of `workspace_id` (the subscribed one; null before a subscribe): the last
   * message any session got; `undelivered` lists the messages up to it none did (design-docs/
   * workspace-scoping.md section 9: a message is delivered once one session has it)
   */
  delivered_up_to: number; workspace_id?: string | null;
  undelivered?: number[];
  /** the sessions `workspace_id`'s messages go to (empty: the first session to read them) */
  bound?: string[];
  /** every connected consumer/session (per-session consumers, dtk) */
  sessions?: SessionPresence[];
}
export interface Thread {
  id: string; anchor: string | null; selection: TimeSpan | null; author: string;
  created_at_ms: number; messages: Message[];
}
/** A tier-2 run in the snapshot (no code text, no streams: GET /api/code/{id} has them). */
export interface CodeBrief {
  id: string; status: "running" | "ok" | "failed"; exec_status: string | null;
  inputs: string[]; outputs: string[]; author: string; created_at_ms: number;
  finished_at_ms: number | null; duration_s: number | null; rerun_of: string | null;
  error: string | null; restarted: boolean;
}
export interface CodeOutput {
  name: string; dataset: string; representation: string; rows: number; caveats: string[];
  /** always true since x2x (spec §5.3: every output is citable); false on nodes stored before */
  evidence_ok: boolean;
  /** uncertainty status: no_uncertainty | input_uncertainty_unknown | uncertainty_not_propagated */
  uncertainty?: string | null;
}
export interface CodeIssue { name: string; code: string; message: string }
/** A tier-2 run in full (spec §5.2). Finished nodes are immutable; a re-run is a new node. */
export interface CodeNode extends Omit<CodeBrief, "outputs"> {
  code: string; timeout_s: number | null; stdout: string; stderr: string; result: string | null;
  traceback: string | null; truncated: boolean; outputs: CodeOutput[]; issues: CodeIssue[];
}
export interface Snapshot {
  panels: Panel[]; annotations: Annotation[]; hypotheses: Hypothesis[];
  findings: Finding[]; gaps: Gap[]; threads: Thread[];
  /** the workspace's log seq the snapshot was read at (seqs are per workspace) */
  seq: number;
  /** the workspace it is of (every object in it carries the same workspace_id) */
  workspace_id: string;
  code?: CodeBrief[];
  groups?: PanelGroup[];
  /** closed, kept and reopenable (the "Closed" list) */
  closed_panels?: Panel[];
  closed_groups?: { id: string; kind: string; key: string; panels: string[] }[];
  workspace: SnapshotWorkspace;
}
/** One role of a panel group: its panel, or the gap where its signal is missing (bead czt.3). */
export interface GroupRole {
  role: string; metric: string | null; panel: string | null; form: string | null;
  view: "lines" | "fleet" | "heatmap" | "model" | "gap" | "error"; members: number | null; notes: string[];
  suggestion: { name: string; type: string; labels: string[] } | null; why: string | null;
  gap: string | null; error: string | null;
  /** binding_verdict (bead czt.4): this role against its reference windows */
  verdict?: RoleVerdict | null;
}
export interface RoleVerdict {
  status: "changed" | "no_change" | "insufficient" | "error" | string;
  direction: "higher" | "lower" | null; pattern: string | null; text: string | null; at_capacity: boolean;
  onset?: { at: string | null; interval?: [string | null, string]; before?: string; basis: string };
  /** spec §5.4: special_cause (changed), common_cause (no change), undetermined (change on suspect data) */
  source?: VariationSource;
}
/** binding_verdict's summary: which golden signal moved first, against what, at what alpha. */
export interface GroupVerdict {
  text: string; first: string | null; moved: string[]; reference: string; alpha: number; at_ms: number;
}
/** A USE / RED / Little's law binding drawn as one linked group of panels. */
export interface PanelGroup {
  id: string; kind: string; key: string; source: string; author: string; created_at_ms: number;
  start_ms: number; end_ms: number; step_ms: number; basis: "binding" | "suggestion" | "supplied";
  binding_origin: string | null; suggestion: string | null; join_on: string[];
  matchers: Record<string, string>; error_matcher: string | null; roles: GroupRole[];
  notes: string[]; closed: boolean; reframed_from: string | null;
  verdict?: GroupVerdict | null;
  /** "1mo" | "1q" | "1y" when every member follows that calendar cadence, which step_ms cannot state */
  calendar_step?: string | null;
}

export class ApiError extends Error {
  status: number;
  error: string;
  hint: string | null;
  issues: unknown[];
  constructor(status: number, error: string, hint: string | null = null, issues: unknown[] = []) {
    super(`${status} ${error}${hint ? ` (${hint})` : ""}`);
    this.name = "ApiError";
    this.status = status;
    this.error = error;
    this.hint = hint;
    this.issues = issues;
  }
}

async function json<T>(resp: Response): Promise<T> {
  if (!resp.ok) {
    const text = await resp.text();
    let body: { error?: string; hint?: string; issues?: unknown[] } = {};
    try { body = JSON.parse(text); } catch { /* non-JSON error body */ }
    throw new ApiError(resp.status, body.error ?? text, body.hint ?? null, body.issues ?? []);
  }
  return resp.json() as Promise<T>;
}

/**
 * The workspace this tab shows (the URL's `#/w/<wid>`, set by the workspace store on a
 * navigation): workspace-scoped calls go to `/api/w/<wid>/...`, and the daemon refuses one
 * naming an object of another workspace (409 with its `workspace_id`).
 */
let viewed = "";
export const setViewedWorkspace = (wid: string): void => { viewed = wid; };
export const viewedWorkspace = (): string => viewed;
/** `/api/w/<viewed>` + `rest` (rest starts with "/"). */
export const ws = (rest: string, wid: string = viewed): string => `/api/w/${encodeURIComponent(wid)}${rest}`;

export const postJSON = <T>(path: string, body: unknown = {}) =>
  fetch(path, {
    method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body),
  }).then((r) => json<T>(r));

/** `catalog`: the daemon keeps a catalog.db (t2e5.9); absent from older daemons, meaning yes */
export interface Health { ok: boolean; version: string; commit: string; last_seq: number; catalog?: boolean }
export const fetchHealth = () => fetch("/api/health").then((r) => json<Health>(r));

/** Workspace `wid`'s snapshot (its board, read at one `seq` of its log). */
export const fetchSnapshot = (wid: string) => fetch(ws("/snapshot", wid)).then((r) => json<Snapshot>(r));
/** Newest first (most recently used); `closed` lists closed ones too. */
export interface WorkspaceList { workspaces: WorkspaceInfo[]; more: number }
export const fetchWorkspaces = (closed = false) =>
  fetch(`/api/workspaces${closed ? "?closed=1" : ""}`).then((r) => json<WorkspaceList>(r));
export const createWorkspace = (title: string, question?: string) =>
  postJSON<{ workspace: WorkspaceInfo }>("/api/workspaces", question ? { title, question } : { title });
export const updateWorkspace = (id: string, patch: { title?: string; question?: string }) =>
  postJSON<WorkspaceInfo>(`/api/workspaces/${encodeURIComponent(id)}/update`, patch);
/** Closed: read-only, kept, reopenable (the Charts workspace cannot be closed). */
export const closeWorkspace = (id: string) =>
  postJSON<WorkspaceInfo>(`/api/workspaces/${encodeURIComponent(id)}/close`);
export const reopenWorkspace = (id: string) =>
  postJSON<WorkspaceInfo>(`/api/workspaces/${encodeURIComponent(id)}/reopen`);
/** Where an object lives (a link to it from another workspace's page). */
export const locateObject = (id: string) =>
  fetch(`/api/objects/${encodeURIComponent(id)}`).then((r) => json<{ id: string; workspace_id: string }>(r));
/** What a workspace delete removed (counts) and the datasets it kept because others use them. */
export interface WorkspaceDeleted {
  deleted: string; title: string; datasets_kept: string[]; cited_by: string[]; cited_by_total: number;
  removed: { panels: number; objects: number; events: number; datasets: number; run_dirs: number; catalog_pointers: number; edges_elsewhere: number };
}
/** Irreversible: only a closed workspace; the daemon wants the id repeated as `confirm`. */
export const deleteWorkspace = (id: string) =>
  postJSON<WorkspaceDeleted>(`/api/workspaces/${encodeURIComponent(id)}/delete`, { confirm: id });
export const setHypothesisHidden = (id: string, hidden: boolean, reason?: string) =>
  postJSON<Hypothesis>(ws(`/hypotheses/${encodeURIComponent(id)}/hidden`), reason ? { hidden, reason } : { hidden });

export const pinHighlight = (object: string, note?: string) =>
  postJSON<unknown>(ws("/highlights"), note ? { object, note } : { object });
export const clearHighlight = (object: string) => postJSON<unknown>(ws(`/highlights/${object}/clear`));
/** "Investigate this": a new investigation seeded with a copy of a Charts panel (the tab opens it). */
export const promotePanel = (id: string) =>
  postJSON<{ workspace: WorkspaceInfo; panel: string }>(ws(`/panels/${encodeURIComponent(id)}/promote`));
export const closePanel = (id: string) => postJSON<unknown>(ws(`/panels/${id}/close`));
export const reopenPanel = (id: string) => postJSON<Panel>(ws(`/panels/${id}/reopen`));
export const reopenGroup = (id: string) => postJSON<PanelGroup>(ws(`/groups/${id}/reopen`));
export const closeGroup = (id: string) => postJSON<PanelGroup>(ws(`/groups/${id}/close`));
/** The same group over a selected window: a new group, this one stays. */
export const reframeGroup = (id: string, start_ms: number, end_ms: number) =>
  postJSON<PanelGroup>(ws(`/groups/${id}/reframe`), { start_ms, end_ms });

export const fetchCode = (id: string) => fetch(ws(`/code/${encodeURIComponent(id)}`)).then((r) => json<CodeNode>(r));
/** Run a node's code again on the same inputs: answers with the NEW node once it has finished. */
export const rerunCode = (id: string) => postJSON<CodeNode>(ws(`/code/${encodeURIComponent(id)}/rerun`));

/** `marginal: false` asks the server to skip the marginal reference fetch (simple mode never shows it). */
export const fetchPanelData = (id: string, width: number, marginal = true) =>
  fetch(ws(`/panels/${id}/data?width=${width}${marginal ? "" : "&marginal=0"}`)).then((r) => json<PanelData>(r));

export const reportRender = (r: { panel: string; render_ms: number; points: number; width_px: number; height_px?: number }) =>
  postJSON<{ budget_exceeded: boolean }>(ws("/render-report"), r);

/** The snapshot's workspace block: no counts or last activity (those come with the list). */
export type SnapshotWorkspace = Pick<WorkspaceInfo, "id" | "title" | "question" | "closed" | "kind" | "created_at_ms">;

/** A frame every tab gets, whatever it is subscribed to (`stream: "global"`): the global log's
 * events (sources, workspace deletes; `seq` of that log, `workspace_id` null), a workspace's
 * registry change (created, updated, closed, reopened), or an `agent.notice`. */
export interface GlobalFrame {
  stream: "global"; type: string; workspace_id: string | null; actor?: string;
  seq?: number; object_id?: string | null; payload?: Record<string, unknown>;
}
/** The agent created or answered something in a workspace this tab is not subscribed to. */
export interface AgentNotice extends GlobalFrame {
  type: "agent.notice"; workspace_id: string; event: string; object: string | null;
  /** the workspace's title */
  title: string; summary: string | null;
}
/** The subscription's own frames: `subscribed {head}` (the replay after `since` follows),
 * `reset {head}` (`since` was past the log's head: the daemon has other state, resync), `gone`
 * (the workspace was deleted, or is not there). */
export interface SubscriptionFrame { type: "subscribed" | "reset" | "gone"; workspace_id: string; head?: number }

export interface SocketHandlers {
  onEvent: (e: WorkspaceEvent) => void;
  onPresence?: (p: Presence) => void;
  onGlobal?: (f: GlobalFrame) => void;
  onSubscription?: (f: SubscriptionFrame) => void;
  onOpen?: () => void;
  onClose?: () => void;
}

export interface UiSocket {
  /** subscribe to `wid` after `since` (now, and again from `since()` on every reconnect) */
  subscribe(wid: string, since: () => number): void;
  stop(): void;
}

/**
 * `/ws`, one socket per tab: presence and global frames always; after a `subscribe` frame, the
 * subscribed workspace's log (replayed after `since`, then live). Every frame names its
 * workspace; the caller drops any not of the workspace it shows.
 */
export function openSocket(handlers: SocketHandlers): UiSocket {
  let socket: WebSocket | null = null;
  let stopped = false;
  let want: { wid: string; since: () => number } | null = null;
  const send = () => {
    if (want && socket?.readyState === WebSocket.OPEN) {
      socket.send(JSON.stringify({ type: "subscribe", workspace_id: want.wid, since: want.since() }));
    }
  };
  const connect = () => {
    const proto = location.protocol === "https:" ? "wss" : "ws";
    socket = new WebSocket(`${proto}://${location.host}/ws`);
    socket.onopen = () => {
      handlers.onOpen?.();
      send();
    };
    socket.onmessage = (m) => {
      try {
        const frame = JSON.parse(m.data);
        if (frame.kind === "presence") handlers.onPresence?.(frame as Presence);
        else if (frame.stream === "global") handlers.onGlobal?.(frame as GlobalFrame);
        else if (frame.seq === undefined && ["subscribed", "reset", "gone"].includes(frame.type)) {
          handlers.onSubscription?.(frame as SubscriptionFrame);
        } else handlers.onEvent(frame as WorkspaceEvent);
      } catch (e) {
        console.error("malformed workspace event", e, m.data);
      }
    };
    socket.onclose = () => {
      if (stopped) return;
      handlers.onClose?.();
      setTimeout(connect, 1000);
    };
  };
  connect();
  return {
    subscribe(wid, since) {
      want = { wid, since };
      send();
    },
    stop() { stopped = true; socket?.close(); },
  };
}

export const selectYView = (id: string, body: { mode?: string; lo?: number; hi?: number; suggestion?: string; baseline?: string }) =>
  postJSON<Panel>(ws(`/panels/${id}/y-view`), body);

export const setMarginal = (id: string, reference: "previous" | "week" | "profile" | null) =>
  postJSON<Panel>(ws(`/panels/${id}/marginal`), { reference });

export const setPointSize = (id: string, size: "S" | "M" | "L" | "XL" | null) =>
  postJSON<Panel>(ws(`/panels/${id}/point-size`), { size });

export const selectDataView = (id: string, view: string) => postJSON<Panel>(ws(`/panels/${id}/data-view`), { view });

/** Recompute a panel's y context, e.g. once its operating profile has finished computing. */
export interface OutcomeSplit { label: string; excluded: string[]; success: { panel: string; values: string[] } | null; failure: { panel: string; values: string[] } | null; note?: string }
export const splitOutcome = (id: string) => postJSON<OutcomeSplit>(ws(`/panels/${id}/split-outcome`));
export const reframePanel = (id: string, index: number) => postJSON<{ panel: Panel }>(ws(`/panels/${id}/reframe`), { index });
export const refreshYContext = (id: string) => postJSON<unknown>(ws(`/panels/${id}/y-context`));

/** bead geje: a renderable line-series payload alongside the aggregate `summary` — the preview
 * dataset is unattached to any panel, so `series`/`effective_step_ms`/`start_ms`/`end_ms` are
 * the only way the UI can actually draw it. Absent only for a representation the preview
 * render pipeline doesn't support yet (e.g. distribution), in which case the caller falls back
 * to the summary-only badge. */
export interface PreviewResult {
  dataset: string; summary: unknown;
  series?: SeriesData[]; effective_step_ms?: number; start_ms?: number; end_ms?: number;
}
export const previewPanel = (id: string, start: string, end: string, width?: number) =>
  postJSON<PreviewResult>(ws(`/panels/${id}/preview`), { start, end, ...(width ? { width } : {}) });
export const rescopePanel = (id: string, start: string, end: string) =>
  postJSON<{ panel: Panel }>(ws(`/panels/${id}/rescope`), { start, end });
export const fetchDefaultRange = () =>
  fetch(ws("/default-range")).then((r) => json<{ default_range: string }>(r));
export const setDefaultRange = (value: string) =>
  postJSON<{ default_range: string }>(ws("/default-range"), { default_range: value });

/** Switch reference layers; turning the ghost on makes the daemon fetch last week. */
export const setOverlays = (id: string, body: Partial<OverlayFlags>) =>
  postJSON<unknown>(ws(`/panels/${id}/overlays`), body);

/** The metric card behind a panel (bead 2as.12). */
export interface CardClaim { value: unknown; origin: string; confidence: number; basis: string | null }
export interface CardField {
  field: string; editable: boolean; value: unknown; origin: string | null; confidence: number | null;
  basis: string | null; conflict: boolean; claims: CardClaim[];
}
export interface CardRelation { subject: string; kind: string; object: string; origin: string; confidence: number; contested: boolean; basis: string | null }
export interface CardBinding { kind: string; key: string; roles: Record<string, string | null>; join_on: string[]; origin: string; confidence: number; contested: boolean }
export interface CardMetric {
  metric: string; present: boolean;
  family?: { role: "family"; members: number; status: string } | { role: "member"; template: string; dimension: string | null; inherited: boolean } | null; fields: CardField[]; relations: CardRelation[]; bindings: CardBinding[];
  gaps: { id: string; binding: string; role: string }[];
}
export interface MetricCard {
  source: string; learned: boolean; metrics: CardMetric[];
  /** a code output's card: no catalog metrics behind it, the producer instead */
  produced_by?: { kind: "code"; node: string; output: string; parents: string[] };
  profile: {
    available: boolean; reason?: string; window_ms?: number; stale?: boolean; series_total?: number;
    range?: Record<string, number | null>; seasonal?: { period: string; amplitude: number | null }; caveats?: string[];
  };
  quality: {
    step_ms: number; resolution_ms: number; scrape_interval_ms: number | null; scrape_interval_reason: string | null;
    series: number; gap_pct: number | null;
    resets: { measured: boolean; reason?: string; window_ms?: number; series?: number; samples?: number; resets?: number; small_decreases?: number; negatives?: number; verdict?: string; scanned_ms?: number };
    cardinality: { in_panel: number; catalog: number | null };
  };
}
export const fetchCard = (id: string) => fetch(ws(`/panels/${id}/card`)).then((r) => json<MetricCard>(r));
/** The user confirms (current value) or edits a catalog field: recorded as origin "user". */
export const postClaim = (source: string, metric: string, field: string, value: unknown) =>
  postJSON<unknown>(ws("/catalog/claims"), { source, metric, field, value });

/** The catalog view (bead 2as.13): one page of the catalog with provenance per row. */
export interface CatalogRow {
  metric: string; present: boolean;
  type: string | null; unit: string | null; role: string | null; bounds: string | null;
  origins: Record<string, string>; confidences: Record<string, number>;
  conflicts: string[]; findings: { kind: string; id: string }[]; verdict: string | null; reviewed: boolean;
  /** name-template families (bead 2as.16): this row IS a family / belongs to one */
  is_family: boolean; family: string | null; dimension: string | null; family_members: number | null;
  family_info?: { template: string; members: number; distinct: number; status: "detected" | "confirmed"; decided_by: string | null } | null;
}
export interface CatalogPage {
  source: string; total: number; offset: number; rows: CatalogRow[];
  summary: { metrics: number; reviewed: number; conflicts: number; findings: number; families: number; family_members: number };
}
export const fetchCatalog = (params: URLSearchParams) =>
  fetch(`/api/catalog?${params}`).then((r) => json<CatalogPage>(r));
export const fetchCatalogMetric = (source: string, metric: string) =>
  fetch(`/api/catalog/${encodeURIComponent(source)}/${encodeURIComponent(metric)}`).then((r) => json<CardMetric>(r));
export interface SourceInfo { name: string; url?: string; live?: boolean }
export const fetchSources = () => fetch("/api/sources").then((r) => json<{ sources: SourceInfo[] }>(r));

export interface FamilyMembers {
  template: string; members: number; distinct: number; status: string; offset: number;
  members_page: { metric: string; dimension: string }[];
}
export const fetchFamilyMembers = (source: string, template: string, offset = 0) =>
  fetch(`/api/catalog/${encodeURIComponent(source)}/families/${encodeURIComponent(template)}/members?offset=${offset}`).then((r) => json<FamilyMembers>(r));
/** The user confirms a name family, or splits it into ordinary metrics for good. */
export const decideFamily = (source: string, template: string, action: "confirm" | "split") =>
  postJSON<unknown>(ws("/catalog/families"), { source, template, action });


/** Retrospective proposals (bead 3fs.4): Claude proposes, the user decides. */
export interface LessonScope { source: string; service?: string | null; metric_family?: string | null; labels?: Record<string, string> }
export type LessonState = "proposed" | "approved" | "rejected" | "refuted" | "expired";
export interface LessonItem {
  id: string; text: string; scope: LessonScope; evidence: string[];
  status: Exclude<LessonState, "expired">; state: LessonState; author: string; workspace: string;
  created_at_ms: number; expires_at_ms: number; decided_at_ms: number | null; comment: string | null;
  proposed_text: string | null; refuted_by: string[]; refute_reason: string | null;
  scope_check: { covered_by: string[]; partial: { id: string; why: string }[] };
  evidence_where: Record<string, string | null>;
}
export interface CatalogProposalItem {
  id: string; source: string; metric: string; field: string; value: unknown; confidence: number;
  basis: string; evidence: string[]; status: "proposed" | "approved" | "rejected"; author: string;
  workspace: string; created_at_ms: number; decided_at_ms: number | null; decided_value: unknown;
  edited: boolean; comment: string | null; evidence_where: Record<string, string | null>;
}
export interface Proposals { catalog: CatalogProposalItem[]; lessons: LessonItem[]; pending: number }
export const fetchProposals = () => fetch("/api/proposals").then((r) => json<Proposals>(r));
export interface Decision { decision: "approve" | "reject"; comment?: string; text?: string; expires?: string; value?: unknown }
export const decideProposal = (id: string, body: Decision) =>
  postJSON<unknown>(ws(`/proposals/${encodeURIComponent(id)}/decide`), body);
export const refuteLesson = (id: string, reason: string) =>
  postJSON<LessonItem>(ws(`/lessons/${encodeURIComponent(id)}/refute`), { reason });
