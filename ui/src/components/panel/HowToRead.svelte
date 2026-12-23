<script lang="ts">
  import type { ReadText } from "../../lib/howToRead";

  // The ? popover (bead ko3e): how to read the chart a panel (or group) is showing now. It sits in
  // the panel's flow under the header, so it covers neither the chart nor any control, and stays
  // open while the panel is used: a view switch inside the panel swaps the text in place. Esc, a
  // click outside the panel, or ? again close it.
  let { sections, open = $bindable(false), scope, trigger }: {
    sections: (ReadText & { key: string })[];
    open?: boolean;
    /** the panel or group: a click outside it closes the popover */
    scope: HTMLElement | undefined;
    /** the ? button, focused again on Esc */
    trigger?: HTMLElement | undefined;
  } = $props();

  $effect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (scope && !scope.contains(e.target as Node)) open = false;
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      open = false;
      trigger?.focus();
    };
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  });
</script>

{#if open && sections.length}
  <div class="how-to-read" data-how-to-read-pop data-how-to-read-keys={sections.map((s) => s.key).join(",")}>
    {#each sections as s (s.key)}
      <p data-how-to-read-key={s.key}><b>{s.title}.</b> {s.text}</p>
    {/each}
  </div>
{/if}
