<script lang="ts">
  // threads anchored on a sidebar object (hypothesis/finding/gap card, code-run or closed-panel
  // annotation row), rendered under it (mtkf); the Sidebar decides which anchors have a home
  import { getContext } from "svelte";
  import type { Thread } from "../lib/api";
  import { mode } from "../lib/mode.svelte";
  import PanelThread from "./PanelThread.svelte";
  import ThreadSummary from "./panel/ThreadSummary.svelte";

  let { anchor }: { anchor: string } = $props();
  const threadsFor = getContext<((id: string) => Thread[]) | undefined>("anchoredThreads");
  const threads = $derived(threadsFor?.(anchor) ?? []);
</script>

{#if threads.length > 0}
  <div class="threads anchored-threads">
    {#each threads as thread (thread.id)}
      {#if mode.effective === "simple"}<ThreadSummary {thread} />{:else}<PanelThread {thread} />{/if}
    {/each}
  </div>
{/if}
