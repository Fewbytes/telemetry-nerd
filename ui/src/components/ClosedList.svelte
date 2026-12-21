<script lang="ts">
  import { reopenGroup, reopenPanel, type Snapshot } from "../lib/api";
  import { closedEntries } from "../lib/closed";

  let { snapshot }: { snapshot: Snapshot | null } = $props();
  const entries = $derived(closedEntries(snapshot));
  let error = $state<string | null>(null);

  const reopen = (kind: "panel" | "group", id: string) =>
    (kind === "group" ? reopenGroup(id) : reopenPanel(id)).then(() => (error = null), (e) => (error = String(e)));
</script>

{#if entries.length > 0}
  <details class="closed-list" data-closed-list>
    <summary>Closed ({entries.length})</summary>
    <ul>
      {#each entries as e (e.id)}
        <li data-closed-id={e.id}>
          <span class="obj-id">{e.id}</span>
          <span class="label">{e.label}</span>
          <button type="button" aria-label="Reopen {e.id}" onclick={() => reopen(e.kind, e.id)}>Reopen</button>
        </li>
      {/each}
    </ul>
    {#if error}<div class="error" role="alert">{error}</div>{/if}
  </details>
{/if}

<style>
  .closed-list { margin-top: 1rem; font-size: 0.9em; color: var(--muted, #666); }
  summary { cursor: pointer; }
  ul { list-style: none; margin: 0.4rem 0 0; padding: 0; display: flex; flex-direction: column; gap: 0.3rem; }
  li { display: flex; align-items: center; gap: 0.6rem; }
  .label { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
</style>
