<script lang="ts">
  import { BAR_VALUE_ROOM_PX, barLabelGutterPx, layoutBarGroups } from "../chart/bar";
  import { PALETTE_DARK, PALETTE_LIGHT } from "../chart/toUplot";
  import { theme } from "../lib/theme.svelte";
  import type { BarOrder, BarScale, BarSeries } from "../chart/bar";

  let { series, order, width, unit = null, scale = "linear" }:
    { series: BarSeries[]; order: BarOrder; width: number; unit?: string | null; scale?: BarScale } = $props();

  const layout = $derived(layoutBarGroups(series, order, scale));
  const palette = $derived(theme.effective === "light" ? PALETTE_LIGHT : PALETTE_DARK);
  const grouped = $derived(series.length > 1);
  const ratio = $derived(scale === "ratio");
  let asTable = $state(false);

  const THICKNESS = 22; // px per bar (horizontal) and the chart height when vertical
  const AXIS_PX = 52; // value-axis gutter: tick labels left of vertical bars
  const AXIS_BELOW_PX = 30; // value-axis band under horizontal bars: tick labels and the axis title
  const labelGutter = $derived(barLabelGutterPx(layout.categories));
  const vertical = $derived(layout.orientation === "vertical");
  const plotHeight = $derived(vertical ? 180 : layout.categories.length * THICKNESS * series.length);
  // value labels sit beyond the bar's outer end, both ways from the baseline: room at both ends
  const plotWidth = $derived(vertical ? width - AXIS_PX : Math.max(80, width - labelGutter - 2 * BAR_VALUE_ROOM_PX));
  const along = $derived(vertical ? plotHeight : plotWidth);
  // a category's slot holds its series' bars side by side
  const slot = $derived(vertical ? plotWidth / layout.categories.length : THICKNESS * series.length);
  const barSlot = $derived(slot / series.length);
  // vertical value labels turn upright when a bar is too narrow for them
  const turned = $derived(vertical && barSlot < 34);
  // value axis position (px) of a domain fraction: vertical grows upward, horizontal rightward
  const at = (f: number) => (vertical ? along * (1 - f) : along * f);
  // horizontal ratio bars: a band above the plot for the no-change label
  const topPad = $derived(!vertical && ratio ? 14 : 0);
  const valueRoom = $derived(vertical ? (turned ? BAR_VALUE_ROOM_PX : BAR_VALUE_ROOM_PX / 2) : 0);
  const origin = $derived(vertical ? `translate(${AXIS_PX} ${valueRoom})` : `translate(${labelGutter + BAR_VALUE_ROOM_PX} ${topPad})`);
  const svgHeight = $derived(vertical ? plotHeight + 2 * valueRoom + 20 : plotHeight + AXIS_BELOW_PX + topPad);
  const axisTitle = $derived(ratio ? `ratio${unit ? ` (${unit})` : ""}, log scale` : unit ?? "unit unknown");
  // a bar above the baseline grows away from it (up / right); the label sits past its outer end
  const above = (span: [number, number], base: number) => span[0] >= base - 1e-9;
</script>

<div class="bar-plot" data-bar-plot data-orientation={layout.orientation} data-bar-scale={scale}>
  <button type="button" class="view-toggle" data-bar-table-toggle aria-pressed={asTable} onclick={() => (asTable = !asTable)}>
    {asTable ? "view as chart" : "view as table"}
  </button>
  {#if grouped}
    <div class="legend">
      {#each layout.seriesLabels as name, j (name)}<span data-bar-series={name}><i style:background={palette[j]}></i>{name}</span>{/each}
    </div>
  {/if}
  {#if ratio}
    <div class="scale-note" data-bar-ratio-note>ratios on a log axis centred on ×1 (no change): bars up are higher than the baseline, bars down lower</div>
  {/if}
  {#if asTable}
    <table data-bar-table>
      <thead><tr><th>label</th>{#each layout.seriesLabels as name (name)}<th>{name}{unit ? ` (${unit})` : ""}</th>{/each}</tr></thead>
      <tbody>
        {#each layout.table as row (row.label)}<tr><td>{row.label}</td>{#each row.values as v, j (j)}<td>{v}</td>{/each}</tr>{/each}
      </tbody>
    </table>
  {:else}
    <svg width={width} height={svgHeight} role="img"
      aria-label={`${ratio ? "ratio " : ""}bar chart, ${layout.categories.length} categories, ${series.length} series`}>
      <g transform={origin}>
        <!-- value axis: light gridlines and labelled ticks; the baseline is drawn on top below -->
        <g data-bar-axis>
          {#each layout.ticks as t (t.value)}
            {@const p = at(t.at)}
            <line class="grid" x1={vertical ? 0 : p} x2={vertical ? plotWidth : p} y1={vertical ? p : 0} y2={vertical ? p : plotHeight} />
            <text class="tick" data-bar-tick={t.label} x={vertical ? -6 : p} y={vertical ? p + 4 : plotHeight + 14}
              text-anchor={vertical ? "end" : "middle"}>{t.label}</text>
          {/each}
          <text class="axis-title" data-bar-axis-title x={vertical ? -AXIS_PX + 4 : plotWidth / 2} y={vertical ? -valueRoom + 10 : plotHeight + 27}
            text-anchor={vertical ? "start" : "middle"} font-style={unit || ratio ? "normal" : "italic"}>{axisTitle}</text>
        </g>
        {#each layout.categories as cat, i (cat.label)}
          {#each cat.bars as bar, j (j)}
            {@const pos = i * slot + j * barSlot}
            {#if bar.span}
              {@const a = at(bar.span[0])}
              {@const b = at(bar.span[1])}
              {@const up = above(bar.span, layout.baseline)}
              {@const tip = vertical ? (up ? Math.min(a, b) : Math.max(a, b)) : (up ? Math.max(a, b) : Math.min(a, b))}
              <rect data-bar={cat.label} data-bar-series={layout.seriesLabels[j]} data-bar-direction={up ? "up" : "down"} fill={palette[j]}
                x={vertical ? pos + barSlot * 0.1 : Math.min(a, b)} y={vertical ? Math.min(a, b) : pos + 2}
                width={vertical ? barSlot * 0.8 : Math.max(1, Math.abs(b - a))} height={vertical ? Math.max(1, Math.abs(b - a)) : barSlot - 4} />
              {#if bar.whisker}
                {@const w0 = at(bar.whisker[0])}
                {@const w1 = at(bar.whisker[1])}
                {@const c = vertical ? pos + barSlot / 2 : pos + barSlot / 2}
                <g class="whisker" data-bar-whisker={cat.label}>
                  {#if vertical}
                    <line x1={c} x2={c} y1={w0} y2={w1} /><line x1={c - 4} x2={c + 4} y1={w0} y2={w0} /><line x1={c - 4} x2={c + 4} y1={w1} y2={w1} />
                  {:else}
                    <line y1={c} y2={c} x1={w0} x2={w1} /><line y1={c - 4} y2={c + 4} x1={w0} x2={w0} /><line y1={c - 4} y2={c + 4} x1={w1} x2={w1} />
                  {/if}
                </g>
              {/if}
              {#if layout.valueLabels}
                {@const reach = bar.whisker ? (vertical ? (up ? Math.min(tip, at(bar.whisker[1])) : Math.max(tip, at(bar.whisker[0]))) : (up ? Math.max(tip, at(bar.whisker[1])) : Math.min(tip, at(bar.whisker[0])))) : tip}
                {#if turned}
                  <text class="value" data-bar-value={cat.label} transform={`translate(${pos + barSlot / 2 + 4} ${up ? reach - 3 : reach + 3}) rotate(-90)`}
                    text-anchor={up ? "start" : "end"}>{bar.text}</text>
                {:else}
                  <text class="value" data-bar-value={cat.label}
                    x={vertical ? pos + barSlot / 2 : (up ? reach + 4 : reach - 4)}
                    y={vertical ? (up ? reach - 3 : reach + 12) : pos + barSlot / 2 + 4}
                    text-anchor={vertical ? "middle" : up ? "start" : "end"}>{bar.text}</text>
                {/if}
              {/if}
            {:else}
              <text class="value" data-bar-missing={cat.label} x={vertical ? pos + barSlot / 2 : at(layout.baseline) + 4}
                y={vertical ? at(layout.baseline) - 3 : pos + barSlot / 2 + 4} text-anchor={vertical ? "middle" : "start"}>no value</text>
            {/if}
          {/each}
          <text class="label" x={vertical ? i * slot + slot / 2 : -6 - BAR_VALUE_ROOM_PX} y={vertical ? plotHeight + valueRoom + 14 : i * slot + slot / 2 + 4}
            text-anchor={vertical ? "middle" : "end"}>{cat.label}</text>
        {/each}
        <line data-bar-baseline class:reference={ratio} stroke="currentColor" opacity={ratio ? 0.9 : 0.5} stroke-width={ratio ? 1.5 : 1}
          stroke-dasharray={ratio ? "5 3" : undefined}
          x1={vertical ? 0 : at(layout.baseline)} x2={vertical ? plotWidth : at(layout.baseline)}
          y1={vertical ? at(layout.baseline) : 0} y2={vertical ? at(layout.baseline) : plotHeight} />
        {#if ratio}
          <!-- under the x1 tick, in the axis gutter, clear of the bars -->
          <text class="reference-label" data-bar-no-change x={vertical ? -6 : at(layout.baseline)} y={vertical ? at(layout.baseline) + 14 : -3}
            text-anchor={vertical ? "end" : "middle"}>no change</text>
        {/if}
      </g>
    </svg>
  {/if}
</div>

<style>
  .bar-plot { font-size: 12px; color: var(--muted, #666); }
  .view-toggle { font-size: 12px; margin-bottom: 4px; }
  .legend { display: flex; gap: 12px; margin-bottom: 4px; }
  .legend i { display: inline-block; width: 10px; height: 10px; margin-right: 4px; }
  .scale-note { margin-bottom: 4px; }
  .value, .label, .tick, .axis-title, .reference-label { fill: currentColor; }
  .reference-label { font-size: 10px; font-weight: 600; }
  .grid { stroke: currentColor; opacity: 0.12; }
  .whisker line { stroke: currentColor; stroke-width: 1.5; }
  table { border-collapse: collapse; }
  td, th { padding: 2px 10px; text-align: left; }
</style>
