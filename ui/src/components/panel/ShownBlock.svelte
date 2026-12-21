<script lang="ts">
  // what the panel shows (dataset, step, provenance, time range) and the query behind it
  import type { PanelData } from "../../lib/api";
  import { isSuppliedSample, provenanceParts, provenanceText, shownWhat, type FleetView, type HeatView } from "../../lib/panelNotes";
  import { fmtDatasetStep, fmtInstant } from "../../lib/format";

  let { data, heatView, fleetView, openCode }: {
    data: PanelData;
    heatView: HeatView;
    fleetView: FleetView;
    openCode: ((id: string) => void) | undefined;
  } = $props();

  const parts = $derived(provenanceParts(data.dataset));
</script>

<div class="shown">
  <p class="what">{shownWhat(data, heatView, fleetView)}</p>
  <p class="where">
    <span data-provenance>{#if parts}{@const [pre, node, post] = parts}{pre}<button type="button" class="ref-chip obj-id" data-code-link={node} title="View the code of {node}" onclick={() => openCode?.(node)}>{node}</button>{post}{:else}{provenanceText(data.dataset)}{/if}</span>{#if !isSuppliedSample(data)} · {fmtInstant(data.dataset.start_ms)} – {fmtInstant(data.dataset.end_ms)} · step
        {fmtDatasetStep(data.dataset, data.effective_step_ms)}{/if}
  </p>
</div>
<details class="query">
  <summary>Query</summary>
  <pre><code>{data.dataset.expr}</code></pre>
</details>
