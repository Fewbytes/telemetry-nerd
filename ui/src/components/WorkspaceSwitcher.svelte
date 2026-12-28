<script lang="ts">
  import {
    closeWorkspace, createWorkspace, deleteWorkspace, fetchWorkspaces, reopenWorkspace, updateWorkspace,
    type Snapshot, type WorkspaceInfo,
  } from "../lib/api";
  import { workspaceHref } from "../lib/route";
  import { focusAfterRender } from "../lib/focus";
  import { defaultTitle, sortForSwitcher, withWorkspace, withoutWorkspace } from "../lib/workspaces";

  let { active, workspaces, onopen, onsaved }: {
    active: Snapshot["workspace"] | null;
    workspaces: WorkspaceInfo[];
    /** the popover opened: refetch the list so rows, counts and "ago" are current */
    onopen?: () => void;
    /** a create, rename, close or reopen landed: the workspace as the daemon saved it */
    onsaved?: (w: WorkspaceInfo) => void;
  } = $props();

  let open = $state(false);
  let showClosed = $state(false);
  // null until the full fetch lands: the list of open ones stays on screen meanwhile
  let closedList = $state.raw<WorkspaceInfo[] | null>(null);
  let renaming = $state<string | null>(null);
  // the closed row whose "Delete permanently?" confirm step is showing
  let confirmingDelete = $state<string | null>(null);
  let creating = $state(false);
  let error = $state<string | null>(null);
  let root = $state<HTMLElement>();
  let trigger = $state<HTMLButtonElement>();
  let now = $state(Date.now());

  const activeId = $derived(active?.id ?? "");
  // the list is fresher than the snapshot after a rename of the viewed workspace
  const title = $derived(workspaces.find((w) => w.id === activeId)?.title ?? active?.title ?? "…");
  const rows = $derived(sortForSwitcher(showClosed && closedList ? closedList : workspaces, activeId));

  // while open with "Show closed" on, refetch the full list whenever the open one changes;
  // a later request (or closing / switching off) supersedes any response still in flight
  let closedReq = 0;
  $effect(() => {
    void workspaces;
    const n = ++closedReq;
    if (!open || !showClosed) { closedList = null; return; }
    fetchWorkspaces(true)
      .then((l) => { if (n === closedReq) closedList = l.workspaces; })
      .catch((e) => { if (n === closedReq) error = String(e); });
  });

  /** Show workspace `id` in this tab: the URL names it (nothing changes on the daemon). */
  const navigate = (id: string) => { location.hash = workspaceHref(id); };

  // "ago" ticks only while the popover is open
  $effect(() => {
    if (!open) return;
    now = Date.now();
    const t = setInterval(() => (now = Date.now()), 30_000);
    return () => clearInterval(t);
  });

  // one request at a time: a double or held Enter must not create two workspaces
  let busy = false;
  const run = (action: () => Promise<WorkspaceInfo>, done?: () => void, then?: (id: string) => void) => {
    if (busy) return;
    busy = true;
    action()
      .then((w) => {
        error = null;
        then?.(w.id);
        if (closedList) closedList = withWorkspace(closedList, w, true);
        onsaved?.(w);
        done?.();
      })
      .catch((e) => (error = String(e)))
      .finally(() => (busy = false));
  };

  // irreversible: only from the row's confirm step; the daemon refuses an open or still-cited
  // workspace and says why (shown in the error line)
  const remove = (w: WorkspaceInfo) => {
    if (busy) return;
    busy = true;
    deleteWorkspace(w.id)
      .then(() => {
        error = null;
        confirmingDelete = null;
        if (closedList) closedList = withoutWorkspace(closedList, w.id);
        onopen?.();
        refocus(".ws-new-btn"); // its row is gone: focus stays in the popover
      })
      .catch((e) => (error = String(e)))
      .finally(() => (busy = false));
  };

  const close = () => {
    open = false; renaming = null; confirmingDelete = null; creating = false; showClosed = false; error = null;
    trigger?.focus();
  };

  /** an inline edit ended: put focus back on the button that opened it */
  const refocus = (selector: string) => focusAfterRender(() => root?.querySelector<HTMLElement>(selector));

  const ago = (ms: number): string => {
    const s = Math.max(0, (now - ms) / 1000);
    if (s < 60) return "just now";
    if (s < 3600) return `${Math.floor(s / 60)}m ago`;
    if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
    return `${Math.floor(s / 86400)}d ago`;
  };

  const focusOnMount = (el: HTMLInputElement) => el.focus();
  // the confirm step starts on Cancel, so a stray Enter keeps the workspace
  const focusButtonOnMount = (el: HTMLButtonElement) => el.focus();

  const create = (e: KeyboardEvent & { currentTarget: HTMLInputElement }) => {
    if (e.key === "Escape") { e.stopPropagation(); creating = false; refocus(".ws-new-btn"); return; }
    if (e.key !== "Enter") return;
    const t = e.currentTarget.value.trim() || defaultTitle(new Date());
    run(() => createWorkspace(t).then((r) => r.workspace), close, navigate);
  };

  const rowSel = (id: string, sub: string) => `[data-workspace-id="${CSS.escape(id)}"] ${sub}`;

  const rename = (e: KeyboardEvent & { currentTarget: HTMLInputElement }, w: WorkspaceInfo) => {
    if (e.key === "Escape") { e.stopPropagation(); renaming = null; refocus(rowSel(w.id, ".ws-rename")); return; }
    if (e.key !== "Enter") return;
    const t = e.currentTarget.value.trim();
    const sel = rowSel(w.id, ".ws-rename");
    if (!t || t === w.title) { renaming = null; refocus(sel); return; }
    run(() => updateWorkspace(w.id, { title: t }), () => { renaming = null; refocus(sel); });
  };

  const onkeydown = (e: KeyboardEvent) => {
    if (e.key === "Escape") { close(); return; }
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    if ((e.target as HTMLElement).tagName === "INPUT") return;
    const stops = [...(root?.querySelectorAll<HTMLElement>(".ws-open, .ws-new-btn") ?? [])];
    const i = stops.indexOf(document.activeElement as HTMLElement);
    const next = stops[Math.min(stops.length - 1, Math.max(0, i + (e.key === "ArrowDown" ? 1 : -1)))];
    next?.focus();
    e.preventDefault();
  };
</script>

<svelte:window onpointerdown={(e) => { if (open && root && !root.contains(e.target as Node)) close(); }} />

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="workspace-switcher" bind:this={root} {onkeydown}>
  <button
    type="button" class="ws-trigger" bind:this={trigger} aria-expanded={open} aria-controls="ws-popover"
    onclick={() => { if (open) close(); else { now = Date.now(); open = true; onopen?.(); } }}
  >
    <span class="ws-title">{title}</span><span aria-hidden="true">▾</span>
  </button>
  {#if open}
    <div class="ws-popover" id="ws-popover">
      <ul aria-label="Investigations">
        {#each rows as w (w.id)}
          <li class="ws-row" class:current={w.id === activeId} class:closed={w.closed} data-workspace-id={w.id}>
            {#if renaming === w.id}
              <input
                class="ws-input" aria-label="Rename workspace" value={w.title} maxlength="120" use:focusOnMount
                onkeydown={(e) => rename(e, w)} onblur={() => (renaming = null)}
              />
            {:else if confirmingDelete === w.id}
              <span class="ws-confirm" role="alert">Delete “{w.title}” permanently? This cannot be undone.</span>
              <button type="button" class="ws-act ws-danger" aria-label="Delete {w.title} permanently" onclick={() => remove(w)}>Delete</button>
              <button type="button" class="ws-act ws-cancel" aria-label="Keep {w.title}" use:focusButtonOnMount onclick={() => { confirmingDelete = null; refocus(rowSel(w.id, ".ws-delete")); }}>Cancel</button>
            {:else}
              <a class="ws-open" href={workspaceHref(w.id)} title={w.question ?? undefined} aria-current={w.id === activeId ? "page" : undefined} onclick={() => close()}>
                <span class="ws-name">{w.title}</span>
                <span class="ws-meta">
                  {#if w.closed}closed · {/if}{ago(w.last_activity_ms)} · {#if w.kind === "charts"}{w.counts.panels} chart{w.counts.panels === 1 ? "" : "s"}{:else}{w.counts.findings} finding{w.counts.findings === 1 ? "" : "s"}{/if}
                </span>
              </a>
              <button type="button" class="ws-act ws-rename" aria-label="Rename {w.title}" onclick={() => (renaming = w.id)}>Rename</button>
              {#if !w.closed && w.kind !== "charts"}
                <button type="button" class="ws-act ws-close" aria-label="Close {w.title}" title="read-only, kept: reopen it any time" onclick={() => run(() => closeWorkspace(w.id))}>Close</button>
              {/if}
              {#if w.closed}
                <button type="button" class="ws-act ws-reopen" aria-label="Reopen {w.title}" onclick={() => run(() => reopenWorkspace(w.id))}>Reopen</button>
                <button type="button" class="ws-act ws-delete" aria-label="Delete {w.title}" onclick={() => { error = null; confirmingDelete = w.id; }}>Delete</button>
              {/if}
            {/if}
          </li>
        {/each}
      </ul>
      {#if creating}
        <input
          class="ws-input" aria-label="New investigation title" maxlength="120" placeholder={defaultTitle(new Date())}
          use:focusOnMount onkeydown={create}
        />
      {:else}
        <button type="button" class="ws-new-btn" onclick={() => (creating = true)}>New investigation</button>
      {/if}
      <label class="ws-show-closed"><input type="checkbox" bind:checked={showClosed} /> Show closed</label>
      {#if error}<p class="ws-error" role="alert">{error}</p>{/if}
    </div>
  {/if}
</div>

<style>
  .workspace-switcher { position: relative; }
  .ws-trigger {
    display: inline-flex; align-items: center; gap: 6px; font: inherit; font-size: 13px; max-width: 280px;
    background: var(--bg); color: var(--fg); border: 1px solid var(--border); border-radius: 4px; padding: 2px 8px; cursor: pointer;
  }
  .ws-title { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .ws-popover {
    position: absolute; right: 0; top: calc(100% + 6px); z-index: 10; width: min(420px, calc(100vw - 32px));
    background: var(--bg); border: 1px solid var(--border); border-radius: 8px; padding: 8px;
    font-size: 13px; box-shadow: 0 4px 16px rgb(0 0 0 / 0.15);
  }
  ul { list-style: none; margin: 0 0 6px; padding: 0; max-height: 50vh; overflow-y: auto; }
  .ws-row { display: flex; align-items: center; gap: 4px; padding: 2px 0; }
  .ws-row.current .ws-name { font-weight: 600; }
  .ws-row.closed { opacity: 0.7; }
  .ws-open {
    flex: 1; min-width: 0; display: flex; flex-direction: column; align-items: flex-start; text-align: left;
    font: inherit; background: none; color: var(--fg); border: 0; padding: 4px 6px; cursor: pointer; border-radius: 4px;
    text-decoration: none;
  }
  .ws-open:hover, .ws-act:hover, .ws-new-btn:hover { background: var(--code-bg); }
  .ws-name { max-width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .ws-meta { font-size: 11px; color: var(--muted); }
  .ws-act, .ws-new-btn {
    font: inherit; font-size: 12px; background: none; color: var(--muted); border: 1px solid var(--border);
    border-radius: 4px; padding: 2px 6px; cursor: pointer;
  }
  .ws-new-btn { width: 100%; text-align: left; color: var(--fg); }
  .ws-input {
    width: 100%; box-sizing: border-box; font: inherit; background: var(--bg); color: var(--fg);
    border: 1px solid var(--border); border-radius: 4px; padding: 3px 6px;
  }
  .ws-show-closed { display: flex; align-items: center; gap: 6px; margin-top: 8px; font-size: 12px; color: var(--muted); }
  .ws-confirm { flex: 1; min-width: 0; padding: 4px 6px; color: var(--fg); }
  .ws-danger { color: var(--error); border-color: var(--error); }
  .ws-error { margin: 6px 0 0; font-size: 12px; color: var(--error); }
</style>
