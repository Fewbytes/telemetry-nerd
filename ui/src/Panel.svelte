<script lang="ts">
  import { tick, untrack } from "svelte";
  import uPlot from "uplot";
  import { objectHref } from "./lib/route";
  import "uplot/dist/uPlot.min.css";
  import {
    closePanel, promotePanel, viewedWorkspace, fetchPanelData, previewPanel, refreshYContext, reframePanel, rescopePanel, splitOutcome, reportRender, selectYView, setMarginal, selectDataView, setPointSize, setOverlays,
    type Annotation, type Panel, type PanelData, type Thread, type Where, type YView,
  } from "./lib/api";
  import { isInBounds, nowAnchor, parseRelative, presetRange, type RangePreset, type Viewport } from "./chart/viewport";
  import { sliceSeries, type PreviewRender } from "./chart/preview";
  import { applyPointSize, drawsMarkers as plotDrawsMarkers, withPointsMode, rgba, seriesName, toUplot, type PointSizeName } from "./chart/toUplot";
  import { drawRug, facetTop, hitRug, rugAxisExtra, rugCells, rugHeight, rugTop, rugHint, rugMoreLabel, type RugCell } from "./chart/rug";
  import { panelNotes, type FleetView, type HeatView } from "./lib/panelNotes";
  import { panelLoadingState } from "./lib/loading";
  import { getContext } from "svelte";
  import { windowBadge } from "./lib/coverage";
  import { focusRects, notesAt, unknownReasons } from "./chart/focus";
  import ChartTip from "./components/ChartTip.svelte";
  import { fmtSI, fmtStep } from "./lib/format";
  import { axisGutterSize, placeTip, type HoverTip } from "./chart/plotKit";
  import { setupCanvas } from "./chart/canvas";
  import { drawnFor, type DataViewName } from "./chart/dataview";
  import SpectrumPlot from "./components/SpectrumPlot.svelte";
  import SpectrogramPlot from "./components/SpectrogramPlot.svelte";
  import SpcPlot from "./components/SpcPlot.svelte";
  import BarPlot from "./components/BarPlot.svelte";
  import LittlesPlot from "./components/LittlesPlot.svelte";
  import SeasonalPlot from "./components/SeasonalPlot.svelte";
  import MatrixHeat from "./components/MatrixHeat.svelte";
  import SampleHistogram from "./components/SampleHistogram.svelte";
  import FleetPlot from "./components/FleetPlot.svelte";
  import { fleetStats, fleetY } from "./chart/fleet";
  import { shortNamer } from "./chart/seriesNames";
  import { fmtRatio, indexSeries, ratioTicks } from "./chart/indexed";
  import { drawMarginal, marginalHeader } from "./chart/marginal";
  import { overlayDraw } from "./chart/overlays";
  import { badgeText, contextStrip, nonZeroOrigin, resolveY, stripExtent, yStats } from "./chart/yview";
  import { measureFirstDraw } from "./chart/measureDraw";
  import { drawAnnotations, drawOps, readAnnotationColors } from "./chart/annotations";
  import { plotColors, theme } from "./lib/theme.svelte";
  import SelectionMenu from "./components/SelectionMenu.svelte";
  import PanelThread from "./components/PanelThread.svelte";
  import { panelThreads as threadsOnPanel } from "./lib/threadHomes";
  import ThreadSummary from "./components/panel/ThreadSummary.svelte";
  import NotesList from "./components/panel/NotesList.svelte";
  import CompactText from "./components/panel/CompactText.svelte";
  import { heatOutlineText, heatPercentileHint, spectrogramLegend } from "./lib/captions";
  import ShownBlock from "./components/panel/ShownBlock.svelte";
  import NerdControls from "./components/panel/NerdControls.svelte";
  import OverflowMenu from "./components/panel/OverflowMenu.svelte";
  import SimpleMeta from "./components/panel/SimpleMeta.svelte";
  import SimpleToolbar from "./components/panel/SimpleToolbar.svelte";
  import HowToRead from "./components/panel/HowToRead.svelte";
  import { howToRead } from "./lib/howToRead";
  import type { LittlesView } from "./chart/littles";
  import type { SeasonalView } from "./chart/seasonal";
  import { mode } from "./lib/mode.svelte";
  import PinButton from "./components/PinButton.svelte";
  import MetricCard from "./components/MetricCard.svelte";
  import HeatmapPlot from "./components/HeatmapPlot.svelte";
  import PercentilePlot from "./components/PercentilePlot.svelte";
  import CountStrip from "./components/CountStrip.svelte";
  import { colormap } from "./chart/colormap";
  import { colorMaxOf } from "./chart/heatmap";
  import { DEFAULT_QUANTILES, QUANTILE_CHOICES, MAX_QUANTILES, overlay, qLabel, toggleQuantile } from "./chart/percentiles";
  import DistributionPlot from "./components/DistributionPlot.svelte";
  import { DIST_VIEWS, distTitle, neutralDistTitle, type DistView } from "./lib/distTitle";
  import { GROUP_GUTTER_PX, GROUP_LABEL_PX, type GroupLink } from "./lib/groupLink.svelte";
  import { msAt, xAt } from "./lib/groups";
  import { exportPanelPdf, exportPanelPng } from "./chart/exportPanel";
  import { collapsedPanels } from "./lib/collapsed.svelte";
  import { DEFAULT_PANEL_HEIGHT, MAX_PANEL_HEIGHT, MIN_PANEL_HEIGHT, readPanelHeight, resizedHeight, writePanelHeight } from "./chart/panelHeight";

  let { panel, annotations = [], threads = [] }: {
    panel: Panel; annotations?: Annotation[]; threads?: Thread[];
  } = $props();

  // one role of a panel group (bead czt.3): shared x domain, linked crosshair and selection
  const link = getContext<GroupLink | undefined>("panelGroup");
  // the plot area (CSS px, relative to the plot container) of whichever renderer is showing
  let area = $state<{ left: number; top: number; width: number; height: number } | null>(null);
  let facetsH = $state(0);
  const areaOf = (u: uPlot): void => {
    if (!link || !plotEl) return;
    const dpr = window.devicePixelRatio || 1;
    const host = plotEl.getBoundingClientRect(), root = u.root.getBoundingClientRect();
    const next = {
      left: root.left - host.left + u.bbox.left / dpr, top: root.top - host.top + u.bbox.top / dpr,
      width: u.bbox.width / dpr, height: u.bbox.height / dpr,
    };
    if (!area || Object.entries(next).some(([k, v]) => Math.abs(v - area![k as keyof typeof next]) > 0.5)) area = next;
  };
  $effect(() => {
    // heatmap / percentile facets share the AXIS_LEFT gutter of their canvases
    if (link && data?.kind === "heatmap" && fetchWidth) area = { left: GROUP_GUTTER_PX, top: 0, width: fetchWidth - GROUP_GUTTER_PX, height: facetsH };
  });
  $effect(() => {
    // the fleet's member x time view has its own rows: no crosshair there
    if (link && data?.kind === "fleet" && fleetView !== "band" && fleetView !== "quantiles") area = null;
  });
  const onLinkedMove = (e: MouseEvent) => {
    if (!link || !area) return;
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const y = e.clientY - r.top;
    link.hover(y >= area.top && y <= area.top + area.height ? msAt(e.clientX - r.left, link.domain, area.left, area.width) : null);
  };
  const linkedX = (ms: number): number | null =>
    link && area ? xAt(Math.min(Math.max(ms, link.domain[0]), link.domain[1]), link.domain, area.left, area.width) : null;

  // Brush-select + annotation rendering for a chart kind that renders its own uPlot instance
  // (fleet, seasonal, spc, littles -- "time" wires both of these itself inline below, and
  // heatmap/percentile wire brush-select via their own onBrush prop but draw no annotations,
  // their x-axis being a derived tile/window index; spectrogram does both on its own canvas). The child component only needs cursor.drag
  // enabled for x; setSelect reads the selection the same way "time"'s own inline hook does,
  // correcting for the child's own position within .plot via live getBoundingClientRect (never a
  // guessed offset -- the fleet badge bug today was exactly that mistake). draw re-renders
  // whatever this panel's annotations resolve to against the live scale on every redraw, same as
  // "time"'s own draw hook; pushed hooks run from the next redraw on, so one is forced
  // immediately so a region marked just now doesn't wait for an unrelated redraw to appear.
  const brushed = new WeakSet<uPlot>();
  const attachBrush = (u: uPlot): void => {
    if (brushed.has(u) || !plotEl) return;
    brushed.add(u);
    const dpr = window.devicePixelRatio || 1;
    u.hooks.setSelect = u.hooks.setSelect ?? [];
    u.hooks.setSelect.push((uu: uPlot) => {
      const s = uu.select;
      if (s.width < 3 || !plotEl) return;
      const host = plotEl.getBoundingClientRect(), root = uu.root.getBoundingClientRect();
      const dx = root.left - host.left, dy = root.top - host.top;
      selection = {
        x0: uu.posToVal(s.left, "x"),
        x1: uu.posToVal(s.left + s.width, "x"),
        left: dx + s.left + uu.bbox.left / dpr,
        top: dy + uu.bbox.top / dpr + 4,
        width: s.width,
      };
    });
    u.hooks.draw = u.hooks.draw ?? [];
    u.hooks.draw.push((uu: uPlot) => {
      const ops = drawOps(
        panelAnns,
        { min: uu.scales.x.min ?? 0, max: uu.scales.x.max ?? 0 },
        { min: uu.scales.y.min ?? 0, max: uu.scales.y.max ?? 0 },
      );
      annCount = ops.length;
      drawAnnotations(uu, ops, readAnnotationColors(uu.root), window.devicePixelRatio || 1);
    });
    // attachBrush is itself called from inside a draw hook (onPlot): redraw synchronously here
    // would re-enter uPlot's own draw cycle, so defer one tick -- just far enough that the hook
    // just pushed is in place for it, so a region marked now doesn't wait for an unrelated redraw
    queueMicrotask(() => u.redraw(false));
  };
  // opens the read-only code view of the node that produced this panel's data (provided by App)
  const openCode = getContext<((id: string) => void) | undefined>("openCode");
  // t2e5.9: without a catalog there is no metric card to show
  const catalogOn = getContext<(() => boolean) | undefined>("catalogEnabled");
  const panelAnns = $derived(
    annotations.filter((a) => !a.deleted && (a.panel === null || a.panel === panel.id)),
  );
  // content key: the plot effect rebuilds only when this changes — a new
  // annotations ARRAY from an unrelated panel/event must not tear down the
  // plot (it would clear an in-progress brush selection and detach the menu)
  const annKey = $derived(panelAnns.map((a) => `${a.id}:${a.deleted ? "d" : "v"}`).join("|"));
  // threads on this panel or on an annotation drawn only on it (mtkf); the latter name their anchor
  const panelThreads = $derived(threadsOnPanel(threads, panel.id, annotations));

  // Brush selection: x range in seconds (from uPlot scales) + px position over the plot.
  interface Selection { x0: number; x1: number; left: number; top: number; width: number }
  let selection = $state<Selection | null>(null);
  let annCount = $state(0);
  const RESIZE_MIN_PX = 8;
  let plot: uPlot | null = null;
  // chart height (telemetry-nerd-z0mq): a resizable, per-panel, per-viewer preference —
  // persisted in localStorage like the theme choice, not in the workspace/panel spec.
  let chartHeight = $state(untrack(() => readPanelHeight(panel.id) ?? DEFAULT_PANEL_HEIGHT));
  let resizingHeight = $state(false);
  let resizeStartY = 0;
  let resizeStartHeight = 0;
  const KEY_RESIZE_STEP = 20;
  const applyChartHeight = (next: number) => {
    chartHeight = next;
    if (plot) plot.setSize({ width: plot.width, height: next });
  };
  // pointer capture on the handle itself: every subsequent pointermove/up/cancel for this
  // pointerId retargets here regardless of where the pointer physically is, so dragging off
  // the thin strip (or off the window) cannot drop the move handler or leave it dangling —
  // no window-level listeners to forget to remove on unmount or on a pointercancel with no
  // matching pointerup (OS gesture takeover, context menu, window blur mid-drag).
  const startResize = (e: PointerEvent) => {
    if (e.button !== 0) return; // primary button / touch / pen only
    e.preventDefault();
    resizingHeight = true;
    resizeStartY = e.clientY;
    resizeStartHeight = chartHeight;
    (e.currentTarget as Element).setPointerCapture(e.pointerId);
  };
  const onResizeMove = (e: PointerEvent) => {
    if (!resizingHeight) return;
    applyChartHeight(resizedHeight(resizeStartHeight, e.clientY - resizeStartY));
  };
  const endResize = () => {
    if (!resizingHeight) return;
    resizingHeight = false;
    writePanelHeight(panel.id, chartHeight);
  };
  const onHandleKeydown = (e: KeyboardEvent) => {
    if (e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
    e.preventDefault();
    applyChartHeight(resizedHeight(chartHeight, e.key === "ArrowUp" ? -KEY_RESIZE_STEP : KEY_RESIZE_STEP));
    writePanelHeight(panel.id, chartHeight);
  };

  const cancelSelection = () => {
    selection = null;
    plot?.setSelect({ left: 0, top: 0, width: 0, height: 0 });
  };
  $effect(() => {
    // the brush is shown on every panel of the group (and offers the group over that window)
    if (!link) return;
    if (selection) link.select(selection.x0 * 1000, selection.x1 * 1000, panel.id);
    else untrack(() => link.clear(panel.id));
  });

  let plotEl = $state<HTMLDivElement | null>(null);
  let sectionEl = $state<HTMLElement | null>(null);
  let previewEl = $state<HTMLDivElement | null>(null);
  let data = $state.raw<PanelData | null>(null);
  let fetchWidth = $state(0);
  let error = $state<string | null>(null);
  let render = $state<{ ms: number; exceeded: boolean; count: number } | null>(null);
  // Counts reports so observers can tell a new render from one with an identical duration.
  let renderCount = 0;
  // in flight from first load to the latest reload (b0jz): drives the skeleton/overlay below,
  // so "still fetching" never looks like "stalled" or "no data"
  let loading = $state(false);
  const loadState = $derived(panelLoadingState(loading, !!data));

  let requestId = 0;
  // resolves once this request has settled (data applied, error shown, or superseded)
  const load = (width: number): Promise<void> => {
    const id = ++requestId;
    fetchWidth = width;
    loading = true;
    // untracked: callers are effects, and a mode flip alone must not refetch (only a changed dataKey does)
    return fetchPanelData(panel.id, width, untrack(() => !simple))
      .then((d) => {
        if (id !== requestId) return;
        // a reload can drop or move the note that drove the band: no mouseleave/blur will clear it
        focus = null;
        activeNotes = [];
        data = d;
      })
      .catch((e) => { if (id === requestId) error = String(e); })
      .finally(() => { if (id === requestId) loading = false; });
  };

  $effect(() => {
    const el = plotEl;
    if (!el) return;
    load(Math.round(el.clientWidth || 800));
    const ro = new ResizeObserver(() => {
      const w = Math.round(el.clientWidth);
      if (w <= 0) return;
      if (Math.abs(w - fetchWidth) / Math.max(fetchWidth, 1) > 0.1) load(w);
      // ignore sub-threshold jitter (scrollbars, sub-pixel layout): each setSize redraws the plot
      else if (plot && Math.abs(w - margW - plot.width) >= RESIZE_MIN_PX) plot.setSize({ width: w - margW, height: chartHeight });
    });
    ro.observe(el);
    return () => ro.disconnect();
  });


  // y-views (2as.17): the user's pick lives in the panel spec; `pending` is the optimistic value until the snapshot catches up
  let pending = $state<YView | null | undefined>(undefined);
  const chosen = $derived(pending !== undefined ? pending : (panel.spec.y.selected ?? null));
  const viewKey = $derived(JSON.stringify(chosen));
  let bandPick = $state(false);
  let originOff = $state(false);
  // indexed view: series ÷ baseline (log, 1 centred); everything downstream draws `drawn`
  const ix = $derived(
    data?.kind === "time" && (chosen?.mode as string | undefined) === "indexed" && data.index
      ? indexSeries(data.series, data.index, { quantile: data.dataset.representation === "quantile", nMin: data.dataset.n_min ?? null, namer: shortNamer(data.series.map((s) => s.labels)) })
      : null,
  );
  // filtered/raw data views (4ok.9): the user's pick, else Claude's default; optimistic until the snapshot catches up
  let pendingView = $state<DataViewName | null>(null);
  $effect(() => {
    void panel.spec.signal?.selected;
    pendingView = null;
  });
  const viewNow = $derived<DataViewName | null>(
    ((pendingView ?? panel.spec.signal?.selected ?? panel.spec.signal?.default) as DataViewName | undefined) ?? null,
  );
  const filtDrawn = $derived(data?.kind === "time" && data.filter && viewNow ? drawnFor(viewNow, data) : null);
  // marker size: the user's pick lives in the spec; optimistic until the snapshot catches up
  let pendingSize = $state<PointSizeName | null | undefined>(undefined);
  $effect(() => {
    void panel.spec.point_size;
    pendingSize = undefined;
  });
  const pointSizeNow = $derived<PointSizeName | null>(pendingSize !== undefined ? pendingSize : (panel.spec.point_size ?? null));
  let drawsMarkers = $state(false);
  const pickPointSize = (s: PointSizeName | null) => {
    pendingSize = s;
    setPointSize(panel.id, s).catch((e) => { pendingSize = undefined; error = String(e); });
  };
  // a size change restyles the live plot; the data and the plot are not rebuilt
  $effect(() => {
    const s = pointSizeNow;
    if (!plot) return;
    applyPointSize(plot.series, s);
    plot.redraw(false);
  });
  const pickView = (v: DataViewName) => {
    pendingView = v;
    selectDataView(panel.id, v).catch((e) => { pendingView = null; error = String(e); });
  };
  const drawn = $derived(
    ix && !ix.refused ? ix.series : filtDrawn ? filtDrawn.series : data?.kind === "time" ? data.series : [],
  );
  let idxBusy = $state(false);
  const yst = $derived(
    data?.kind === "time"
      ? yStats(drawn, { quantile: data.dataset.representation === "quantile", nMin: data.dataset.n_min ?? null })
      : data?.kind === "fleet" ? fleetStats(data) : null,
  );
  // catalog-derived y inputs (2as.10): natural bounds, physical limit, normal range
  const yctx = $derived(panel.spec.y.context ?? null);
  const yres = $derived(
    data?.kind === "fleet" ? fleetY(data, yctx, chosen) : yst ? (ix?.refused ? { ...resolveY(null, yst, yctx), refused: `${chosen?.label}: ${ix.refused}` } : resolveY(chosen, yst, yctx)) : null,
  );
  // the operating profile is computed on first view: look again a few times until it lands
  $effect(() => {
    if (!yctx?.notes.some((n) => n.startsWith("profile_pending"))) return;
    let tries = 0;
    const t = setInterval(() => {
      if (++tries > 4) return clearInterval(t);
      refreshYContext(panel.id).catch(() => {});
    }, 6000);
    return () => clearInterval(t);
  });
  $effect(() => {
    void panel.spec.y.selected;
    pending = undefined; // server state wins once it arrives
  });
  // indexed needs the server's baseline payload: no optimistic state, show progress until it lands
  const pickIndexed = (baseline: "window" | "previous" | "week") => {
    idxBusy = true;
    bandPick = false;
    selectYView(panel.id, { mode: "indexed", baseline }).catch((e) => (error = String(e))).finally(() => (idxBusy = false));
  };
  const pick = (body: Parameters<typeof selectYView>[1], optimistic: YView | null) => {
    pending = optimistic;
    bandPick = false;
    selectYView(panel.id, body).catch((e) => { pending = undefined; error = String(e); });
  };

  // time-range selector (task 11): viewport is null while showing the panel's committed/fetched range.
  // Picking a preset/typed range previews it in place — a client-side window of already-fetched
  // data when the range is covered (tier 1, no round trip), or a server-fetched dataset otherwise
  // (tier 2) — always with a "preview, not this panel's evidence" treatment (previewRender/
  // chart/preview.ts), never mutating the panel; "keep this range" rescopes it for real, which
  // opens a new panel for that range.
  let viewport = $state<Viewport | null>(null);
  let previewData = $state<{ dataset: string; summary: unknown } | null>(null);
  let previewRender = $state<PreviewRender | null>(null);
  let rangeBusy = $state(false);
  let rangeError = $state<string | null>(null);

  // source of truth for "already fetched": the dataset actually loaded for this panel, not the
  // spec (ChartSpec has no `scope` field — see DatasetMeta.start_ms/end_ms on `data.dataset`).
  const fetchedBounds = (): { start_ms: number; end_ms: number } => ({
    start_ms: data?.kind === "time" ? data.dataset.start_ms : 0,
    end_ms: data?.kind === "time" ? data.dataset.end_ms : 0,
  });

  const applyViewport = (v: Viewport) => {
    viewport = v;
    rangeError = null;
    const fb = fetchedBounds();
    if (data?.kind === "time" && isInBounds(v, fb, data.effective_step_ms)) {
      // tier 1: already have it, just window what's on screen — no round trip
      previewData = null;
      previewRender = {
        series: sliceSeries(data.series, v.start_ms, v.end_ms),
        start_ms: v.start_ms, end_ms: v.end_ms, step_ms: data.effective_step_ms, source: "local",
      };
      return;
    }
    rangeBusy = true;
    previewPanel(panel.id, String(v.start_ms), String(v.end_ms), fetchWidth || 800)
      .then((r) => {
        previewData = r;
        previewRender = r.series
          ? {
              series: r.series, start_ms: r.start_ms ?? v.start_ms, end_ms: r.end_ms ?? v.end_ms,
              step_ms: r.effective_step_ms ?? (data?.kind === "time" ? data.effective_step_ms : 0),
              source: "fetched",
            }
          : null; // a representation the preview pipeline doesn't draw yet (e.g. distribution)
      })
      .catch((e) => (rangeError = String(e)))
      .finally(() => (rangeBusy = false));
  };

  const pickPreset = (preset: RangePreset) =>
    applyViewport(presetRange(preset, nowAnchor(fetchedBounds().end_ms, Date.now())));

  const pickTyped = (text: string) => {
    const v = parseRelative(text, nowAnchor(fetchedBounds().end_ms, Date.now()));
    if (v) applyViewport(v);
    else rangeError = `could not parse "${text}"`;
  };

  const keepThisRange = () => {
    if (!viewport) return;
    rangeBusy = true;
    rescopePanel(panel.id, String(viewport.start_ms), String(viewport.end_ms))
      .then(() => {
        viewport = null;
        previewData = null;
        previewRender = null;
        // the rescoped range arrives as a new panel via the workspace snapshot stream
        // (same pattern as reframe()/splitOutcome() above) — nothing else to do here.
      })
      .catch((e) => (rangeError = String(e)))
      .finally(() => (rangeBusy = false));
  };

  // the preview chart (tier 1 local slice or tier 2 fetched dataset): a small, separate uPlot
  // instance so it never touches the main plot above — it is explicitly NOT this panel's
  // evidence, just a look at the picked range before "keep this range" makes it real.
  $effect(() => {
    const el = previewEl;
    const pr = previewRender;
    if (!el || !pr) return;
    const mode = theme.effective; // tracked: rebuild on a theme flip
    const { stroke, grid, palette } = plotColors(el, mode);
    const model = toUplot(pr.series, { start: pr.start_ms, end: pr.end_ms, step: pr.step_ms }, { palette });
    const width = el.clientWidth || fetchWidth || 800;
    const up = new uPlot(
      {
        width, height: 140, series: model.series, bands: model.bands,
        tzDate: (ts: number) => uPlot.tzDate(new Date(ts * 1e3), "Etc/UTC"),
        scales: { x: { time: true } },
        axes: [
          { stroke, grid: { stroke: grid }, ticks: { stroke: grid } },
          { stroke, grid: { stroke: grid }, ticks: { stroke: grid }, size: axisGutterSize() },
        ],
        cursor: { drag: { setScale: false, x: false, y: false } },
        legend: { show: false },
      },
      model.data, el,
    );
    return () => up.destroy();
  });


  // marginal histogram (4ok.6): server computes it; the toggle lives in the panel spec
  const MARGINAL_W = 84;
  let margEl = $state<HTMLCanvasElement | null>(null);
  let rugEl = $state<HTMLCanvasElement | null>(null);
  let rugCellsNow: RugCell[] = [];
  let rugBounds: [number, number] = [0, 0];
  let rugTip = $state<HoverTip | null>(null);
  // footer note under the pointer/focus -> band on the plot; rug cell under the pointer -> active notes
  let focus = $state<Where | null>(null);
  let activeNotes = $state<string[]>([]);
  function setFocus(w: Where | null) {
    focus = w;
    plot?.redraw(false);
  }
  function onRugLeave() {
    rugTip = null;
    activeNotes = [];
  }
  function onRugMove(e: MouseEvent) {
    if (data?.kind !== "time" || !data.bucket_state) return;
    const c = e.offsetX < rugBounds[0] || e.offsetX > rugBounds[1] ? null : hitRug(rugCellsNow, e.offsetX, e.offsetY);
    if (!c) { onRugLeave(); return; }
    const s = data.bucket_state[c.row];
    activeNotes = notesAt(notes, s.id, c.ts);
    const sd = data.series.find((x) => x.id === s.id);
    const box = plotEl?.getBoundingClientRect();
    if (!box) return;
    const text = rugHint(c, s, data.effective_step_ms, sd?.labels ? seriesName(sd.labels) : s.id, data.dataset.representation !== "quantile", unknownReasons(notes, s.id, c.ts));
    rugTip = placeTip(e.clientX - box.left, e.clientY - box.top, box.width, box.height, text);
  }
  let margBusy = $state(false);
  const indexedOn = $derived((chosen?.mode as string | undefined) === "indexed");
  // session-only: a simple panel can show its nerd rendering without changing the global mode
  let peeked = $state(false);
  const simple = $derived(mode.effective === "simple" && !peeked);
  // the flip swaps the control that was clicked (and the menu's own refocus lands on a detached node), so hand focus to its counterpart
  async function setPeek(on: boolean) {
    peeked = on;
    await tick();
    sectionEl?.querySelector<HTMLElement>(on ? "[data-peek=simple]" : ".overflow > button")?.focus();
  }
  const marg = $derived(!simple && data?.kind === "time" && !indexedOn ? (data.marginal ?? null) : null);
  const margW = $derived(marg ? MARGINAL_W : 0);
  // refetch panel data when what the server computes for it changes (marginal, indexed baseline);
  // simple mode never asks for the marginal, so leaving it for nerd mode (toggle or peek) refetches it
  const dataKey = $derived(JSON.stringify([simple ? null : (panel.spec.marginal ?? null), (panel.spec.y.selected?.mode as string | undefined) === "indexed" ? panel.spec.y.selected : null]));
  let lastKey: string | null = null;
  $effect(() => {
    const k = dataKey;
    if (lastKey !== null && k !== lastKey && fetchWidth) untrack(() => load(fetchWidth));
    lastKey = k;
  });
  const toggleMarginal = (ref: "previous" | "week" | "profile" | null) => {
    margBusy = true;
    setMarginal(panel.id, ref).catch((e) => (error = String(e))).finally(() => (margBusy = false));
  };

  let fleetView = $state<FleetView>("band");
  // the heat view's y axis is members, not values: no y-view chips, badge, context strip or y notes there
  const yIsValues = $derived(!(data?.kind === "fleet" && (fleetView === "heat" || fleetView === "cloud")));
  const notes = $derived(
    data
      ? panelNotes(data.caveats, {
          yScaledToData: panel.spec.y.range_mode === "data" && yIsValues,
          located: data.located,
          yContext: yIsValues ? yctx : null,
          auto: panel.spec.auto ?? null,
          unit: panel.spec.y.unit,
          nMin: data.dataset.n_min ?? null,
          representation: data.dataset.representation,
          filter: data?.kind === "time" && data.filter ? { label: data.filter.filter, reason: data.filter.reason } : null,
          indexed: ix && !ix.refused && data?.kind === "time" && data.index
            ? { label: data.index.label, skipped: ix.skipped, hidden: ix.hidden, nonPositive: ix.nonPositive }
            : null,
          marginal: marg
            ? { what: marg.what, ref: marg.reference.label, n: marg.windows.map((w) => w.n), nMin: marg.n_min, author: marg.author, reason: marg.reason }
            : null,
          yView:
            yIsValues && (chosen || yres?.refused)
              ? { label: chosen?.label ?? "", reason: chosen?.reason ?? null, author: chosen?.author ?? "user", refused: yres?.refused ?? null }
              : null,
        })
      : [],
  );


  // Heatmap facets render independently: report once per fetched dataset, when every facet drew.
  const facetStats = new Map<number, { ms: number; cells: number }>();
  let reportedFor: PanelData | null = null;
  // `again`: single-plot panels with view switches (fleet) report every redraw, not once per dataset
  const onFacetRendered = (i: number, total: number, ms: number, cells: number, facetH: number, again = false) => {
    facetStats.set(i, { ms, cells });
    if (!data || (reportedFor === data && !again) || facetStats.size < total) return;
    reportedFor = data;
    const all = [...facetStats.values()];
    const cellSum = all.reduce((a, f) => a + f.cells, 0);
    const msMax = Math.max(...all.map((f) => f.ms));
    heatCells = cellSum;
    reportRender({ panel: panel.id, render_ms: msMax, points: cellSum, width_px: fetchWidth, height_px: facetH * total })
      .then((r) => (render = { ms: msMax, exceeded: r.budget_exceeded, count: ++renderCount }))
      .catch((e) => (error = String(e)));
  };
  let heatCells = $state(0);
  // heatmap view options (local UI state): colour by count or by share of the column, colormap, quantile outline
  let heatColor = $state<"count" | "density">("count");
  let heatCmap = $state<"viridis" | "cividis">("viridis");
  let heatQ = $state<number | null>(null);
  // percentile-band view of the same payload: no refetch, the server already sent the bands
  let heatView = $state<HeatView>("heatmap");
  let heatQs = $state<number[]>(DEFAULT_QUANTILES);
  // follow the spec when Claude re-shows the panel with other quantiles; local picks last until then
  let specQsKey: string | null = null;
  $effect.pre(() => {
    const qs = panel.spec.layers[0]?.quantiles ?? DEFAULT_QUANTILES;
    const k = JSON.stringify(qs);
    if (k !== specQsKey) {
      specQsKey = k;
      heatQs = qs;
    }
  });
  $effect(() => {
    if (data?.kind === "heatmap") heatView = data.mark === "percentiles" ? "percentiles" : "heatmap";
  });
  // distribution views (histogram | ECDF | quantile | CCDF | Q-Q toggles of one panel): open on the
  // spec's mark and follow it when Claude re-shows the panel on another view (bead ferf); a local
  // pick lasts until then. The title and the "what is shown" caption follow the active view (uqxp).
  let distView = $state<DistView>("histogram");
  let specMarkKey: string | null = null;
  $effect.pre(() => {
    const m = panel.spec.layers[0]?.mark ?? "";
    if (m !== specMarkKey) {
      specMarkKey = m;
      if ((DIST_VIEWS as readonly string[]).includes(m)) distView = m as DistView;
    }
  });
  const title = $derived(
    data?.kind === "histogram"
      ? distTitle({
          question: panel.question, specMark: panel.spec.layers[0]?.mark ?? "", view: distView,
          viewQuestions: panel.spec.view_questions,
          neutral: neutralDistTitle(data.dataset.histogram?.selector, panel.spec.layers[0]?.windows ?? []),
        })
      : panel.question,
  );

  // how to read this chart (bead ko3e): the ? popover's text follows the kind and the views shown now.
  // Little's law and seasonal facets switch views on their own: each reports its view by series id.
  let helpOpen = $state(false);
  let helpBtn = $state<HTMLButtonElement>();
  let littlesViews = $state<Record<string, LittlesView>>({});
  let seasonalViews = $state<Record<string, SeasonalView>>({});
  const facetViews = <V,>(views: Record<string, V>, ids: string[]): V[] => ids.flatMap((id) => (views[id] ? [views[id]] : []));
  const helpSections = $derived(
    data
      ? howToRead(data, {
          heat: heatView, dist: distView, fleet: fleetView,
          littles: data.kind === "littles" ? facetViews(littlesViews, data.series.map((s) => s.id)) : [],
          seasonal: data.kind === "seasonal" ? facetViews(seasonalViews, data.series.map((s) => s.id)) : [],
          indexed: !!ix && !ix.refused, filtered: !!filtDrawn, marginal: !!marg, annotations: annCount > 0,
        })
      : [],
  );

  const close = () => closePanel(panel.id).catch((e) => (error = String(e)));
  // on the Charts page a panel can start an investigation; the daemon then switches to it
  const onChartsPage = getContext<(() => boolean) | undefined>("chartsPage");
  // the new investigation opens in this tab (the URL names it): nothing follows on its own
  const investigate = () =>
    promotePanel(panel.id)
      .then((r) => { location.hash = objectHref(r.workspace.id, r.panel); })
      .catch((e) => (error = String(e)));

  // collapse (telemetry-nerd-y5j4): fold the chart/notes away, keeping just the header. The body
  // below is a bare {#if}, so collapsing unmounts plotEl, which stops the fetch effect that's
  // keyed on it (see the ResizeObserver $effect above) — no separate pause/resume needed.
  const collapsed = $derived(collapsedPanels.has(panel.id));
  const toggleCollapsed = () => collapsedPanels.toggle(panel.id);

  // export (telemetry-nerd-ulh9): save this panel's chart as a PNG or a one-page PDF, for sharing
  // a single finding outside the app. See chart/exportPanel.ts for how the capture works. The PDF
  // also carries the panel's question, provenance and notes/caveats (bead 71qs): a chart without
  // them is misleading once it leaves the app, so the PNG (a bare chart image by design) is the
  // only export that's chart-only.
  let exportBusy = $state<"png" | "pdf" | null>(null);
  const doExport = (kind: "png" | "pdf") => {
    if (!plotEl || !sectionEl || exportBusy) return;
    exportBusy = kind;
    (kind === "png" ? exportPanelPng(panel.id, plotEl) : exportPanelPdf(panel.id, plotEl, sectionEl))
      .catch((e) => (error = String(e)))
      .finally(() => (exportBusy = null));
  };

  // manual refresh (telemetry-nerd-no5u): re-trigger the same load() the plotEl effect runs,
  // for a present-bounded window where new data landed but nothing retriggered a refetch
  const doRefresh = () => load(fetchWidth || 800);

  // reference layers (2as.11): switching one changes the payload, so fetch it again
  let overlayBusy = $state(false);
  const toggleOverlay = (key: "normal" | "limit" | "ghost", on: boolean): Promise<void> => {
    overlayBusy = true;
    return setOverlays(panel.id, { [key]: on })
      .then(() => load(fetchWidth || 800))
      .catch((e) => { error = String(e); })
      .finally(() => (overlayBusy = false));
  };
  // follow-up (2as.19): fast errors flatter latency, so offer success and failure apart
  let splitBusy = $state(false);
  let splitNote = $state<string | null>(null);
  const split = () => {
    splitBusy = true;
    splitNote = null;
    splitOutcome(panel.id)
      .then((r) => {
        const bits = [r.success && `successes ${r.success.panel}`, r.failure && `failures ${r.failure.panel}`].filter(Boolean);
        splitNote = `by ${r.label}: ${bits.join(", ")}${r.excluded.length ? ` (left out: ${r.excluded.join(", ")})` : ""}${r.note ? `. ${r.note}` : ""}`;
      })
      .catch((e) => (error = String(e)))
      .finally(() => (splitBusy = false));
  };
  // reframings (2as.15) are proposals: accepting one opens a new panel, this one is untouched
  let reframeBusy = $state(false);
  const reframe = (i: number) => {
    reframeBusy = true;
    reframePanel(panel.id, i).catch((e) => (error = String(e))).finally(() => (reframeBusy = false));
  };
  // a profile that finishes later arrives as a new y context: look at the layers again
  let ctxKey: string | null = null;
  $effect(() => {
    const k = JSON.stringify(panel.spec.y.context ?? null);
    if (ctxKey !== null && k !== ctxKey && data?.kind === "time") untrack(() => load(fetchWidth || 800));
    ctxKey = k;
  });

  $effect(() => {
    const el = plotEl;
    const d = data;
    if (!d || d.kind !== "time" || !el) return;
    void annKey; // tracked: rebuild the plot when the annotation set changes
    void viewNow; // tracked: filtered/raw switches the drawn series
    void viewKey; // tracked: log/linear scale cannot change in place, so rebuild on a view change
    const bandMode = bandPick; // tracked: band pick drags on y instead of x
    void margW; // tracked: the plot shrinks while the marginal is on
    const m = untrack(() => marg);
    const yr = untrack(() => yres);
    const anns = untrack(() => panelAnns);
    const mode = theme.effective; // tracked: rebuild the plot when the theme flips
    const colors = readAnnotationColors(el);
    const { stroke, grid, palette } = plotColors(el, mode);
    const dpr = window.devicePixelRatio || 1;
    const drawnNow = untrack(() => drawn);
    const model = toUplot(
      drawnNow,
      { start: d.dataset.start_ms, end: d.dataset.end_ms, step: d.effective_step_ms },
      {
        quantile: d.dataset.representation === "quantile",
        nMin: d.dataset.n_min ?? null,
        context: untrack(() => filtDrawn?.context),
        edges: untrack(() => (viewNow === "raw" ? undefined : d.filter?.edges)),
        overlays: overlayDraw(d.overlays),
        palette,
        pointSize: untrack(() => pointSizeNow),
        namer: shortNamer(d.series.map((s) => s.labels)),
      },
    );
    withPointsMode(model.series, uPlot.paths.linear!());
    const width = (el.clientWidth || 800) - margW;
    const rugExtra = rugAxisExtra(d.bucket_state?.length ?? 0);
    const unit = d.panel.spec.y.unit;
    const up = measureFirstDraw(
      (onDraw) =>
        new uPlot(
          {
            width, height: untrack(() => chartHeight), series: model.series, bands: model.bands,
            tzDate: (ts: number) => uPlot.tzDate(new Date(ts * 1e3), "Etc/UTC"),
            scales: {
              x: link ? { time: true, range: (): [number, number] => [link.domain[0] / 1000, link.domain[1] / 1000] } : { time: true },
              y: yr?.range ? { distr: yr.log ? 3 : 1, log: 10, range: () => yr.range! } : {},
            },
            // grouped: a fixed y gutter and no side padding, so every role's x axis lines up
            ...(link ? { padding: [10, 0, 0, 0] as uPlot.Padding } : {}),
            // axis/grid colors from CSS tokens so they follow the theme
            axes: [
              // a rug sits between the plot floor and the tick labels: grow the axis, push the labels
              // below it, and drop the tick marks (they would cut through the rug rows)
              rugExtra > 0
                ? { stroke, grid: { stroke: grid }, ticks: { show: false }, size: 50 + rugExtra, gap: 5 + rugExtra }
                : { stroke, grid: { stroke: grid }, ticks: { stroke: grid } },
              yr?.log && d.index
                ? {
                    label: "ratio to baseline (log)", stroke, grid: { stroke: grid }, ticks: { stroke: grid },
                    splits: () => ratioTicks(yr.range![1]),
                    values: (_u: uPlot, ts: (number | null)[]) => ts.map((t) => (t == null ? "" : fmtRatio(t))),
                  }
                : {
                    label: unit ?? "unit unknown", stroke, grid: { stroke: grid }, ticks: { stroke: grid },
                    // grouped: label + ticks fill exactly the shared gutter (label space counts too)
                    ...(link ? { size: GROUP_GUTTER_PX - GROUP_LABEL_PX, labelSize: GROUP_LABEL_PX, labelGap: 0 } : { size: axisGutterSize() }),
                    values: (_u: uPlot, ts: (number | null)[]) => ts.map((t) => (t == null ? "" : fmtSI(t, unit))),
                  },
            ],
            // brush = x-only selection; we open a menu instead of zooming
            cursor: { drag: bandMode ? { setScale: false, x: false, y: true } : { setScale: false, x: true, y: false }, ...(link ? { x: false } : {}) },
            hooks: {
              ready: [
                (u: uPlot) => {
                  const rows = u.root.querySelectorAll(".u-legend .u-series");
                  model.legendHidden.forEach((i) => rows[i]?.classList.add("tn-hidden"));
                  model.fullNames.forEach((full, i) => { if (full) rows[i]?.setAttribute("title", full); });
                },
              ],
              draw: [
                onDraw,
                (u: uPlot) => {
                  areaOf(u);
                  drawsMarkers = plotDrawsMarkers(u); // sparse or isolated samples depend on the rendered width
                  const ops = drawOps(
                    anns,
                    { min: u.scales.x.min ?? 0, max: u.scales.x.max ?? 0 },
                    { min: u.scales.y.min ?? 0, max: u.scales.y.max ?? 0 },
                  );
                  annCount = ops.length;
                  if (d.index && yr?.log) {
                    const y1 = u.valToPos(1, "y", true);
                    const c = u.ctx;
                    c.save(); c.strokeStyle = stroke; c.lineWidth = 1; c.setLineDash([]);
                    c.beginPath(); c.moveTo(u.bbox.left, y1); c.lineTo(u.bbox.left + u.bbox.width, y1); c.stroke();
                    c.fillStyle = stroke; c.font = `${10 * dpr}px sans-serif`; c.fillText("1 = baseline", u.bbox.left + 4 * dpr, y1 - 3 * dpr);
                    c.restore();
                  }
                  originOff = nonZeroOrigin(u.scales.y.min ?? 0, u.scales.y.max ?? 0, !!yr?.log);
                  if (m && margEl) {
                    const top = u.bbox.top / dpr, bottom = top + u.bbox.height / dpr;
                    const mctx = setupCanvas(margEl, MARGINAL_W, el.clientHeight || chartHeight);
                    if (mctx) drawMarginal(mctx, m.windows, m.n_min, { toPx: (v) => u.valToPos(v, "y"), top, bottom, width: MARGINAL_W, fg: stroke, muted: grid });
                  }
                  if (rugEl && d.bucket_state?.length) {
                    const bs = d.bucket_state;
                    const left = u.bbox.left / dpr;
                    const rctx = setupCanvas(rugEl, u.width, rugHeight(bs.length));
                    if (rctx) {
                      rugEl.style.top = `${rugTop((u.bbox.top + u.bbox.height) / dpr)}px`;
                      // same array toUplot coloured by, so tints match the lines
                      const order = new Map(drawnNow.map((s, k) => [s.id, k]));
                      const grey = getComputedStyle(el).getPropertyValue("--muted").trim();
                      rugCellsNow = rugCells(bs, d.effective_step_ms, (ms) => left + u.valToPos(ms / 1000, "x"));
                      rugBounds = [left, left + u.bbox.width / dpr];
                      const fg = getComputedStyle(el).getPropertyValue("--fg").trim();
                      rctx.save();
                      rctx.beginPath(); rctx.rect(left, 0, u.bbox.width / dpr, rugHeight(bs.length)); rctx.clip();
                      drawRug(rctx, rugCellsNow, {
                        tint: (row) => {
                          const k = order.get(bs[row].id);
                          // not drawn as a line: faint neutral, never the solid EMPTY grey
                          return k === undefined ? rgba(fg, 0.12) : rgba(palette[k % palette.length], 0.2);
                        },
                        grey, line: grey,
                      });
                      rctx.restore();
                    }
                  }
                  const fw = untrack(() => focus);
                  if (fw) {
                    const c = u.ctx, l = u.bbox.left, r = l + u.bbox.width;
                    c.save(); c.fillStyle = getComputedStyle(el).getPropertyValue("--warn").trim(); c.globalAlpha = 0.15;
                    for (const f of focusRects(fw, (ms) => u.valToPos(ms / 1000, "x", true), l, r)) c.fillRect(f.x, u.bbox.top, f.w, u.bbox.height);
                    c.restore();
                  }
                  drawAnnotations(u, ops, colors, dpr);
                },
              ],
              setSelect: [
                (u: uPlot) => {
                  const s = u.select;
                  if (bandMode) {
                    if (s.height >= 3) {
                      const hi = u.posToVal(s.top, "y"), lo = u.posToVal(s.top + s.height, "y");
                      pick({ mode: "band", lo, hi }, { mode: "band", label: "y band", lo, hi });
                    }
                    u.setSelect({ left: 0, top: 0, width: 0, height: 0 }, false);
                    return;
                  }
                  if (s.width < 3) return;
                selection = {
                  x0: u.posToVal(s.left, "x"),
                  x1: u.posToVal(s.left + s.width, "x"),
                  // u.select is relative to the plot area (CSS px);
                  // bbox is in canvas px, so scale it back to CSS px.
                  left: s.left + u.bbox.left / dpr,
                  top: u.bbox.top / dpr + 4,
                  width: s.width,
                };
                },
              ],
            },
          },
          model.data, el,
        ),
      (ms) => {
        reportRender({ panel: panel.id, render_ms: ms, points: model.points, width_px: width })
          .then((r) => (render = { ms, exceeded: r.budget_exceeded, count: ++renderCount }))
          .catch((e) => (error = String(e)));
      },
    );
    plot = up;
    return () => {
      plot = null;
      selection = null;
      up.destroy();
    };
  });
</script>

<svelte:window onkeydown={(e) => { if (e.key === "Escape") bandPick = false; }} />

{#snippet exportButton(kind: "png" | "pdf", label: string)}
  <button
    type="button" class="export" data-export={kind} disabled={!!exportBusy || collapsed}
    title={collapsed ? "Expand the panel to export" : `Save this panel's chart as ${kind === "png" ? "a PNG image" : "a one-page PDF"}`} aria-label="Export panel as {kind.toUpperCase()}"
    onclick={() => doExport(kind)}
  >{exportBusy === kind ? "…" : label}</button>
{/snippet}

<section
  class="panel"
  bind:this={sectionEl}
  id="panel-{panel.id}"
  data-panel-id={panel.id}
  data-annotation-count={annCount}
  data-overlays={data?.kind === "time" ? Object.keys(overlayDraw(data.overlays) ?? {}).join(",") : undefined}
  data-heatmap-cells={data?.kind === "heatmap" ? heatCells : undefined}
  data-percentile-bands={data?.kind === "heatmap" && heatView === "percentiles" ? heatCells : undefined}
  data-render-ms={render ? render.ms.toFixed(1) : undefined}
  data-render-count={render?.count}
  data-budget-exceeded={render ? String(render.exceeded) : undefined}
  data-collapsed={collapsed}
>
  <header>
    <button
      type="button" class="collapse" data-collapse aria-pressed={collapsed} aria-expanded={!collapsed}
      title={collapsed ? "Expand panel" : "Collapse panel"} aria-label={collapsed ? "Expand panel" : "Collapse panel"}
      onclick={toggleCollapsed}
    >{collapsed ? "▸" : "▾"}</button>
    {#if !simple}
      <a class="obj-id" href={objectHref(viewedWorkspace(), panel.id)} title="Panel {panel.id}">{panel.id}</a>
    {/if}
    <span class="question">Q: {title}</span>
    {#if panel.answered_by}
      <a class="status answered-by" href="#finding-{panel.answered_by}">answered → {panel.answered_by}</a>
    {:else}
      <span class="status {panel.status}">{panel.status}</span>
    {/if}
    {#if loading}<span class="loading-tag" data-panel-loading><span class="spinner" aria-hidden="true"></span>{data ? "updating" : "loading"}</span>{/if}
    {#if !simple}
      <PinButton object={panel.id} />
    {/if}
    <button
      type="button" class="help" data-how-to-read bind:this={helpBtn} disabled={collapsed || !data}
      aria-expanded={helpOpen} title="How to read this chart" aria-label="How to read this chart"
      onclick={() => (helpOpen = !helpOpen)}
    >?</button>
    <button
      type="button" class="refresh" data-refresh disabled={collapsed || loading}
      title={collapsed ? "Expand the panel to refresh" : "Reload this panel's data"} aria-label="Refresh panel"
      onclick={doRefresh}
    >⟳</button>
    {#if mode.effective === "simple" && peeked}
      <button
        type="button" class="peek" data-peek="simple"
        title="Back to the simple view of this panel" onclick={() => setPeek(false)}
      >Simple view</button>
    {/if}
    {#if simple}
      <OverflowMenu label="Panel actions">
        <button
          type="button" class="export" data-peek="nerd"
          title="Show this panel's full nerd rendering, until you switch it back" onclick={() => setPeek(true)}
        >Show nerd view</button>
        {@render exportButton("png", "Export PNG")}
        {@render exportButton("pdf", "Export PDF")}
      </OverflowMenu>
    {:else}
      <span class="export-group" role="group" aria-label="Export panel">
        {@render exportButton("png", "PNG")}
        {@render exportButton("pdf", "PDF")}
      </span>
    {/if}
    {#if onChartsPage?.()}
      <button class="investigate" type="button" data-investigate onclick={investigate}>Investigate this</button>
    {/if}
    <button class="close" type="button" aria-label="Close panel" onclick={close}>×</button>
  </header>
  {#if !collapsed}
  <HowToRead sections={helpSections} bind:open={helpOpen} scope={sectionEl ?? undefined} trigger={helpBtn} />
  <!-- the toolbar follows the error with no whitespace between: nerd mode's DOM stays as it was -->
  {#if error}<div class="error">{error}</div>{/if}{#if simple}
    <SimpleToolbar
      {data} {panel} {yst} {yctx} {yIsValues} {chosen} bind:bandPick {idxBusy} {overlayBusy} {rangeBusy} {rangeError}
      {viewport} {previewRender} {viewNow} bind:previewEl
      {toggleOverlay} {pick} {pickIndexed} {pickView} {pickPreset} {keepThisRange}
      pointSize={pointSizeNow} {drawsMarkers} {pickPointSize}
    />
  {/if}
  <!-- svelte-ignore a11y_no_static_element_interactions (pointer tracking for the linked crosshair; the plot itself is the interactive element) -->
  <div bind:this={plotEl} class="plot" style="position: relative"
    onmousemove={link ? onLinkedMove : undefined} onmouseleave={link ? () => link.hover(null) : undefined}>
    {#if loadState === "skeleton"}
      <div class="skeleton" data-panel-skeleton aria-hidden="true"></div>
    {:else if loadState === "overlay"}
      <div class="plot-overlay" data-panel-refetching aria-hidden="true"><span class="spinner"></span></div>
    {/if}
    {#if link && area}
      {@const hx = link.hoverMs != null ? xAt(link.hoverMs, link.domain, area.left, area.width) : null}
      {#if hx != null}
        <div class="xhair" data-xhair style="left:{hx}px;top:{area.top}px;height:{area.height}px"></div>
      {/if}
      {#if link.brush && link.brush.from !== panel.id}
        {@const a = linkedX(link.brush.x0Ms)}
        {@const b = linkedX(link.brush.x1Ms)}
        {#if a != null && b != null && b > a}
          <div class="xbrush" data-linked-brush style="left:{a}px;width:{b - a}px;top:{area.top}px;height:{area.height}px"></div>
        {/if}
      {/if}
    {/if}
    {#if data?.kind === "time" && (data.bucket_state?.length ?? 0) > 0}
      <canvas class="rug" bind:this={rugEl} data-rug aria-label="Coverage rug: where data is missing"
        onmousemove={onRugMove} onmouseleave={onRugLeave}></canvas>
      {#if rugTip}<ChartTip tip={rugTip} class="rug-tip" />{/if}
    {/if}
    {#if marg}
      <canvas class="marginal" bind:this={margEl} data-marginal data-marginal-basis={marg.basis}
        title="{marg.what} · filled: now · dashed: {marg.reference.label}"></canvas>
      <span class="marginal-head" data-marginal-n>{#each marginalHeader(marg.windows, marg.n_min) as line (line)}<span>{line}</span>{/each}</span>
    {/if}
    {#if data && data.kind === "heatmap"}
      {@const hm = data}
      <div class="facets" bind:clientHeight={facetsH}>
      {#if heatView === "percentiles"}
        {#if overlay(hm.series.length, heatQs.length)}
          <PercentilePlot
            data={hm} series={hm.series} qs={heatQs} width={fetchWidth} height={hm.facet_height_px}
            unit={hm.panel.spec.y.unit} focusWhere={focus}
            onRendered={(ms, cells) => onFacetRendered(0, 1, ms, cells, hm.facet_height_px)}
            onBrush={(b) => (selection = { ...b, top: 4 })}
          />
          <CountStrip data={hm} series={hm.series} width={fetchWidth} />
        {:else}
          {#each hm.series as s, i (s.id)}
            <PercentilePlot
              data={hm} series={[s]} qs={heatQs} width={fetchWidth} height={hm.facet_height_px}
              unit={hm.panel.spec.y.unit} focusWhere={focus}
              onRendered={(ms, cells) => onFacetRendered(i, hm.series.length, ms, cells, hm.facet_height_px)}
              onBrush={(b) => (selection = { ...b, top: facetTop(hm.series.map(() => false), i, hm.facet_height_px) })}
            />
            <CountStrip data={hm} series={[s]} width={fetchWidth} />
          {/each}
        {/if}
      {:else}
      {#each hm.series as s, i (s.id)}
        <HeatmapPlot
          data={hm} series={s} width={fetchWidth} height={hm.facet_height_px}
          unit={hm.panel.spec.y.unit}
          color={heatColor} cmapName={heatCmap} overlayQ={heatQ} focusWhere={focus} {notes}
          onRugNotes={(keys) => (activeNotes = keys)}
          onRendered={(ms, cells) => onFacetRendered(i, hm.series.length, ms, cells, hm.facet_height_px)}
          onBrush={(b) => (selection = { ...b, top: facetTop(hm.series.map((f) => !!f.state), i, hm.facet_height_px) })}
        />
        <CountStrip data={hm} series={[s]} width={fetchWidth} />
      {/each}
      {/if}
      </div>
      <div class="legend heat-controls">
        view:
        <button type="button" class:on={heatView === "heatmap"} onclick={() => (heatView = "heatmap")}>heatmap</button>
        <button type="button" class:on={heatView === "percentiles"} onclick={() => (heatView = "percentiles")}>percentile bands</button>
        {#if heatView === "percentiles"}
          · bands:
          {#each QUANTILE_CHOICES as q (q)}
            <button type="button" class:on={heatQs.includes(q)} disabled={!heatQs.includes(q) && heatQs.length >= MAX_QUANTILES}
              onclick={() => (heatQs = toggleQuantile(heatQs, q))}>{qLabel(q)}</button>
          {/each}
          {#if !simple}<span class="hint">{heatPercentileHint(hm.effective_step_ms)}</span>{/if}
        {/if}
      </div>{#if simple && heatView === "percentiles"}<div class="legend" data-heat-hint><CompactText text={heatPercentileHint(hm.effective_step_ms)} /></div>{/if}
      <div class="legend heat-controls">
        colour:
        <button type="button" class:on={heatColor === "count"} onclick={() => (heatColor = "count")}>count</button>
        <button type="button" class:on={heatColor === "density"} onclick={() => (heatColor = "density")}>share of column</button>
        <!-- simple mode: colormap and outline pickers are appearance/analysis knobs (the peek has them);
             an outline already on keeps its basis -->
        {#if simple}
          {#if heatQ !== null && heatView === "heatmap"}<span data-heat-outline>· {heatOutlineText(heatQ)}</span>{/if}
        {:else}
        · colormap:
        <button type="button" class:on={heatCmap === "viridis"} onclick={() => (heatCmap = "viridis")}>viridis</button>
        <button type="button" class:on={heatCmap === "cividis"} onclick={() => (heatCmap = "cividis")}>cividis</button>
        · outline bucket holding:
        {#each [null, 0.5, 0.95, 0.99] as q (q)}
          <button type="button" class:on={heatQ === q} onclick={() => (heatQ = q)}>{q === null ? "none" : `p${q * 100}`}</button>
        {/each}
        {#if heatQ !== null}(only where n ≥ {Math.ceil(10 / (1 - heatQ))}){/if}
        {/if}
      </div>
      {@const cm = colormap(heatCmap)}
      {@const cmax = colorMaxOf(hm.series, heatColor)}
      <div class="legend color-key">
        <span class="ramp" style="background: linear-gradient(to right, {[0, 0.25, 0.5, 0.75, 1].map((t) => cm(t)).join(', ')})"></span>
        {#if heatColor === "count"}
          0 → {Number(cmax.toPrecision(3))} per bucket per {fmtStep(hm.effective_step_ms)}; scale log(1+count) — rare buckets stay visible, counts are not linear in colour
        {:else}
          0 → {(100 * cmax).toPrecision(3)}% of the column, linear
        {/if}
        · no values trimmed · hatched: no data · dimmed: n &lt; {hm.dataset.n_min}{#if hm.value_merge > 1} · {hm.value_merge} source buckets per row{/if}
      </div>
    {/if}
    {#if data && data.kind === "spectrum"}
      <SpectrumPlot data={data} width={fetchWidth} compact={simple} onRendered={(ms, pts) => onFacetRendered(0, 1, ms, pts, 240)} />
    {/if}
    {#if data && data.kind === "spc"}
      {@const sc = data}
      {#each sc.series as s, i (s.id)}
        <SpcPlot data={sc} series={s} width={fetchWidth} compact={simple}
          onRendered={(ms, pts) => onFacetRendered(i, sc.series.length, ms, pts, 220)} onPlot={attachBrush} />
      {/each}
    {/if}
    {#if data && data.kind === "bar"}
      {@const bd = data}
      <BarPlot series={bd.series} order={bd.order} width={fetchWidth} unit={panel.spec.y.unit ?? null} scale={bd.scale ?? "linear"} />
    {/if}
    {#if data && data.kind === "littles"}
      {@const lt = data}
      {#each lt.series as s, i (s.id)}
        <LittlesPlot data={lt} series={s} width={fetchWidth} compact={simple}
          onRendered={(ms, pts) => onFacetRendered(i, lt.series.length, ms, pts, 300)} onPlot={attachBrush}
          onView={(v) => (littlesViews[s.id] = v)} />
      {/each}
      {#if lt.unmatched.length}
        <div class="legend" data-littles-unmatched>Not judged — missing from some signals: {lt.unmatched.map((u) => `${Object.entries(u.labels).map(([k, v]) => `${k}=${v}`).join(", ") || "total"} (no ${u.missing_in.join(", ")})`).join("; ")}</div>
      {/if}
      {#if lt.more_groups}<div class="legend">{lt.more_groups} more groups not drawn (see the check's summary)</div>{/if}
    {/if}
    {#if data && data.kind === "seasonal"}
      {@const sz = data}
      {#each sz.series as s, i (s.id)}
        <SeasonalPlot data={sz} series={s} width={fetchWidth} compact={simple}
          onRendered={(ms, pts) => onFacetRendered(i, sz.series.length, ms, pts, 220)} onPlot={attachBrush}
          onView={(v) => (seasonalViews[s.id] = v)} />
      {/each}
    {/if}
    {#if data && data.kind === "fleet"}
      <FleetPlot data={data} width={fetchWidth} height={chartHeight} range={yres?.range ?? null} unit={panel.spec.y.unit ?? null} bind:view={fleetView} compact={simple} onRendered={(ms, pts, h) => onFacetRendered(0, 1, ms, pts, h ?? chartHeight, true)}
        xRange={link ? [link.domain[0] / 1000, link.domain[1] / 1000] : null} gutter={link ? GROUP_GUTTER_PX : null}
        onPlot={(u) => { if (link) areaOf(u); attachBrush(u); }} />
      <!-- fleet puts a view switcher + encoding/key text ahead of its chart, at a height that
           varies with the view and the key's own content: floating the badge/strip at a fixed
           top offset (as "time" panels do, where the chart is the first thing in .plot) always
           ends up either colliding with that header or guessing too far past it. Flowing them
           here instead, right after that header and before whatever comes next, can't collide
           with content whose height it doesn't know. -->
      {#if yIsValues && yres && yres.effective && (yres.zoomed || yres.log || yres.effective.mode === "semantic" || (yres.reference && chosen?.mode === "reference"))}
        <div class="y-badge-flow" data-y-badge>{badgeText(yres.effective, yres, panel.spec.y.unit, undefined, yctx)}</div>
      {/if}
    {/if}
    {#if data && data.kind === "sample_heatmap"}
      <MatrixHeat {data} compact={simple} />
    {/if}
    {#if data && data.kind === "sample_histogram"}
      <SampleHistogram {data} width={fetchWidth} compact={simple} />
    {/if}
    {#if data && data.kind === "spectrogram"}
      {@const sg = data}
      {#each sg.series as s, i (s.id)}
        <SpectrogramPlot data={sg} series={s} width={fetchWidth} height={chartHeight} annotations={panelAnns}
          onBrush={(b) => (selection = { ...b, top: 4 + i * (chartHeight + 14) })}
          onRendered={(ms, cells) => onFacetRendered(i, sg.series.length, ms, cells, chartHeight)} />
      {/each}
      <div class="legend"><CompactText text={spectrogramLegend(sg)} compact={simple} /></div>
    {/if}
    {#if data && data.kind === "histogram"}
      {@const hg = data}
      {#each hg.series.flatMap((s) => s.windows.map((w) => windowBadge(w, hg.effective_step_ms)).filter((b) => b !== null)) as b, i (i)}
        <span class="chip caveat" data-window-coverage title={b.title}>{b.text}</span>
      {/each}
      {#each hg.series as s, i (s.id)}
        <DistributionPlot
          data={hg} series={s} width={fetchWidth} unit={hg.panel.spec.y.unit} compact={simple} bind:view={distView}
          onRendered={(ms, points) => onFacetRendered(i, hg.series.length, ms, points, 220)}
        />
      {/each}
    {/if}
    {#if data?.kind === "time" && yIsValues && yres && yres.effective && (yres.zoomed || yres.log || yres.effective.mode === "semantic" || (yres.reference && chosen?.mode === "reference"))}
      <span class="y-badge" data-y-badge>{badgeText(yres.effective, yres, panel.spec.y.unit, data.index?.label, yctx)}</span>
    {/if}
    {#if (data?.kind === "time" || data?.kind === "fleet") && yIsValues && yres?.zoomed && yres.range && yst?.all}
      {@const cs = contextStrip(stripExtent(yst.all, yctx), yres.range)}
      <span class="y-strip" style="bottom:{32 + (data.kind === "time" ? rugAxisExtra(data.bucket_state?.length ?? 0) : 0)}px" title="where this view sits within the full data range"><i style="bottom:{cs.bottomPct}%;height:{cs.heightPct}%"></i></span>
    {/if}
    {#if data?.kind === "time" && originOff}<span class="y-origin" data-y-origin>y ≠ 0</span>{/if}
    {#if selection && !previewData}
      {#key selection}
        <SelectionMenu
          panelId={panel.id}
          x0={selection.x0}
          x1={selection.x1}
          left={selection.left}
          top={selection.top}
          width={selection.width}
          onCancel={cancelSelection}
          distribution={data?.kind === "heatmap" || !!data?.dataset.histogram}
        />
      {/key}
    {/if}
  </div>
  {#if !simple && (data?.kind === "time" || data?.kind === "spectrogram" || (data?.kind === "fleet" && (fleetView === "band" || fleetView === "quantiles")))}
    <!-- svelte-ignore a11y_no_static_element_interactions (pointer-drag resize handle; ArrowUp/ArrowDown is the keyboard path) -->
    <!-- svelte-ignore a11y_no_noninteractive_tabindex (a focusable splitter: role=separator is not in svelte-check's interactive-role list) -->
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions (same: the role communicates it to assistive tech even though svelte-check does not recognise it) -->
    <div
      class="resize-handle" class:resizing={resizingHeight}
      role="separator" aria-orientation="horizontal" aria-label="Resize panel height"
      aria-valuenow={chartHeight} aria-valuemin={MIN_PANEL_HEIGHT} aria-valuemax={MAX_PANEL_HEIGHT}
      tabindex={0}
      onpointerdown={startResize} onpointermove={onResizeMove} onpointerup={endResize}
      onpointercancel={endResize} onlostpointercapture={endResize} onkeydown={onHandleKeydown}
    ></div>
  {/if}
  {#if data?.kind === "time" && data.bucket_state_more}
    <div class="rug-more">{rugMoreLabel(data.bucket_state_more)}</div>
  {/if}
  {#if !simple}
    <NerdControls
      {data} {panel} {yst} {yctx} {yIsValues} {chosen} bind:bandPick {idxBusy} {indexedOn}
      {overlayBusy} {splitBusy} {splitNote} {reframeBusy} {margBusy} {rangeBusy} {rangeError}
      {viewport} {previewRender} {viewNow} bind:previewEl
      {toggleOverlay} {split} {reframe} {pick} {pickIndexed} {pickView} {pickPreset} {pickTyped} {keepThisRange} {toggleMarginal}
      pointSize={pointSizeNow} {drawsMarkers} {pickPointSize}
    />
  {/if}
  {#if data}
    {#if simple}
      <SimpleMeta data={data.kind === "histogram" ? { ...data, mark: distView } : data} {heatView} {fleetView} />
    {:else}
      <ShownBlock data={data.kind === "histogram" ? { ...data, mark: distView } : data} {heatView} {fleetView} {openCode} />
    {/if}
    <NotesList {notes} {activeNotes} {setFocus} compact={simple} />
  {/if}
  {#if data && !simple && (catalogOn?.() ?? true)}
    <MetricCard panelId={panel.id} />
  {/if}
  {#if panelThreads.length > 0}
    <div class="threads">
      {#each panelThreads as thread (thread.id)}
        {#if simple}<ThreadSummary {thread} about={thread.anchor !== panel.id} />{:else}<PanelThread {thread} about={thread.anchor !== panel.id} />{/if}
      {/each}
    </div>
  {/if}
  {/if}
</section>
