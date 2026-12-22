<script lang="ts">
  import { getContext, tick } from "svelte";
  import { codeReveal } from "../lib/codeReveal.svelte";
  import { flash, hoverOff, hoverOn } from "../lib/refHighlight";
  import { splitRefs, type RefTarget } from "../lib/refs";

  let { text }: { text: string } = $props();
  const targets = getContext<(() => Map<string, RefTarget>) | undefined>("refs") ?? (() => new Map());
  const openCode = getContext<((id: string) => void) | undefined>("openCode");
  const segments = $derived(splitRefs(text, targets()));

  // a code run's row may be past the run list's fold: ask the list to show it, then outline it
  // once it is rendered
  const enter = (seg: RefTarget) => {
    if (seg.kind !== "code") return hoverOn(seg.domId);
    codeReveal.hovered = seg.id;
    void tick().then(() => { if (codeReveal.hovered === seg.id) hoverOn(seg.domId); });
  };
  const leave = (seg: RefTarget) => {
    hoverOff(seg.domId);
    if (seg.kind === "code" && codeReveal.hovered === seg.id) codeReveal.hovered = null;
  };
</script>

{#each segments as seg}
  {#if "ref" in seg}
    <button
      type="button"
      class="ref-chip obj-id"
      class:closed={seg.closed}
      data-ref={seg.ref}
      title={seg.closed ? `${seg.label} (${seg.kind === "hypothesis" ? "hidden" : "panel closed"})` : seg.label}
      onmouseenter={() => enter(seg)}
      onmouseleave={() => leave(seg)}
      onfocus={() => enter(seg)}
      onblur={() => leave(seg)}
      onclick={() => (seg.kind === "code" ? openCode?.(seg.id) : flash(seg.domId))}>{seg.ref}</button
    >
  {:else}{seg.text}{/if}
{/each}
